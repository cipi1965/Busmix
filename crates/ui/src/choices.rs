//! What the lists offer.

use crate::mixer::Fader;
use busmix_io::{App, BusPlace, Device, From, Goes, Layout, SlotStatus, Sound, SourcePlace, Status};

/// Only Windows has the mixer's own ASIO device. A setup from there can still be changed elsewhere.
const DAWS: bool = cfg!(windows);

/// What a click does.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Adds a source to an input, or removes it
    Source(From),
    /// Sets a bus's device; without a bus, adds one
    Device(Option<usize>, String),
    Rename,
    Microphone(bool),
    /// Whether music programs can record a bus
    Daw(bool),
    /// Shows the maker's own settings for an ASIO device
    Panel(String),
    /// Whether an application is also heard directly
    Direct(usize, bool),
    Duplicate,
    Remove,
    Sound(Sound),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Title(&'static str),
    Line,
    /// The same, between parts that move together
    Break,
    /// A button for the item above it
    Button {
        text: String,
        act: Act,
    },
    /// How many channels a strip has
    Channels(Fader, usize),
    Note(String),
    Problem(String),
    /// An item that can't be chosen now, and why
    Off {
        text: String,
        detail: String,
    },
    Item {
        text: String,
        detail: String,
        chosen: bool,
        act: Act,
    },
}

fn item(text: impl Into<String>, detail: impl Into<String>, chosen: bool, act: Act) -> Row {
    Row::Item { text: text.into(), detail: detail.into(), chosen, act }
}

/// A device's name, which is easier to read in a saved setup, unless another one is called the same.
fn reference(device: &Device, all: &[&Device]) -> String {
    let same = all.iter().filter(|d| d.name == device.name).count();
    if same == 1 && device.name != "default" { device.name.clone() } else { device.id.clone() }
}

/// Each device with how the setup names it, and whether that's the one meant by `now`. The default is first.
fn real(devices: &[Device], input: bool) -> Vec<(&str, String, &Device)> {
    // what one that doesn't work has isn't known
    let has = |d: &Device| d.problem.is_some() || if input { d.inputs > 0 } else { d.outputs > 0 };
    let all: Vec<&Device> = devices.iter().filter(|d| !d.own && has(d)).collect();
    all.iter().map(|d| (d.name.as_str(), reference(d, &all), *d)).collect()
}

fn channels(count: u32) -> String {
    if count == 1 { "1 channel".into() } else { format!("{count} channels") }
}
fn sentence(text: &str) -> String {
    let mut rest = text.chars();
    rest.next().map_or_else(String::new, |c| c.to_uppercase().to_string() + rest.as_str())
}
fn is(device: &Device, named: &str) -> bool {
    device.id == named || device.name == named
}

/// The ASIO device that's in use, not counting what a bus plays to.
fn asio_in_use<'a>(layout: &Layout, but: Option<usize>, devices: &'a [Device]) -> Option<&'a Device> {
    let sources = layout.inputs.iter().flat_map(|i| &i.sources).filter_map(|s| match &s.from {
        From::Device(d) => Some(d),
        _ => None,
    });
    let buses = layout.buses.iter().filter(|b| Some(b.index) != but).filter_map(|b| match &b.goes {
        Goes::Device(d) => Some(d),
        Goes::Virtual { .. } => None,
    });
    let mut used = sources.chain(buses);
    used.find_map(|d| devices.iter().find(|x| is(x, d)).filter(|x| x.is_asio()))
}

/// Puts the ASIO devices in a group of their own, before those of Windows. Each comes with its row.
fn grouped(rows: Vec<(&Device, Row)>, input: bool, in_use: Option<&Device>, title: &'static str) -> Vec<Row> {
    let (asio, others): (Vec<_>, Vec<_>) = rows.into_iter().partition(|(d, _)| d.is_asio());
    let mut all = vec![];
    if asio.is_empty() {
        all.push(Row::Title(title));
        all.extend(others.into_iter().map(|(_, row)| row));
        return all;
    }
    all.push(Row::Title("ASIO"));
    for (device, row) in asio {
        let Row::Item { text, detail, chosen, act } = row else { continue };
        let why = match &device.problem {
            Some(problem) => Some(sentence(problem)),
            None => in_use.filter(|d| d.id != device.id).map(|_| "One at a time".into()),
        };
        if let (Some(detail), false) = (&why, chosen) {
            all.push(Row::Off { text, detail: detail.clone() });
            continue;
        }
        let has = format!("{} in, {} out", device.inputs, device.outputs);
        let detail = why.or(Some(detail).filter(|d| !d.is_empty())).unwrap_or(has);
        let panel = format!("{text} settings");
        all.push(Row::Item { text, detail, chosen, act });
        if chosen && device.problem.is_none() {
            all.push(Row::Button { text: panel, act: Act::Panel(device.id.clone()) });
        }
    }
    all.extend([Row::Break, Row::Title("Windows")]);
    all.extend(others.into_iter().map(|(device, row)| match row {
        Row::Item { text, detail, chosen, act } if detail.is_empty() => {
            let count = if input { device.inputs } else { device.outputs };
            Row::Item { text, detail: channels(count), chosen, act }
        }
        row => row,
    }));
    all
}

/// What an input can be made of. `label` is what the mixer calls a source now.
pub fn sources(
    layout: &Layout,
    input: usize,
    devices: &[Device],
    apps: &[App],
    label: impl Fn(&SourcePlace) -> String,
) -> Vec<Row> {
    let empty = vec![];
    let ours = layout.input(input).map_or(&empty, |i| &i.sources);
    let mut left: Vec<&SourcePlace> = ours.iter().collect();
    // whether a source is in this input, and which other one has it
    let mut find = |is: &dyn Fn(&From) -> bool| {
        let at = left.iter().position(|s| is(&s.from));
        let own = at.map(|at| left.remove(at).from.clone());
        let others = layout.inputs.iter().filter(|i| i.index != input);
        let other =
            others.into_iter().find(|i| i.sources.iter().any(|s| is(&s.from))).map(|i| format!("In {}", i.name));
        (own, other)
    };
    let mut app_rows = vec![];
    for app in apps {
        let (own, other) = find(&|f| *f == From::App(app.id.clone()));
        if own.is_some() || app.regular {
            let detail = other.unwrap_or(if app.playing { "Playing".into() } else { String::new() });
            app_rows.push(item(&app.name, detail, own.is_some(), Act::Source(From::App(app.id.clone()))));
        }
    }
    let mut device_rows = vec![];
    let (own, other) = find(&|f| *f == From::Device("default".into()));
    let default = Act::Source(From::Device("default".into()));
    let default = item("Default input", other.unwrap_or_default(), own.is_some(), default);
    for (name, reference, device) in real(devices, true) {
        let is = |f: &From| matches!(f, From::Device(d) if *d == reference || *d == device.id);
        let (own, other) = find(&is);
        // removing takes the source as the setup names it
        let act = Act::Source(own.clone().unwrap_or(From::Device(reference.clone())));
        device_rows.push((device, item(name, other.unwrap_or_default(), own.is_some(), act)));
    }
    let mut device_rows = grouped(device_rows, true, asio_in_use(layout, None, devices), "Devices");
    let first = device_rows.iter().rposition(|r| matches!(r, Row::Title(_))).map_or(0, |title| title + 1);
    device_rows.insert(first, default);
    let (output, _) = find(&|f| *f == From::Output);
    let (daw, _) = find(&|f| *f == From::Daw);
    // what isn't there now stays in the list, so that it can be removed
    for source in left {
        let row = item(label(source), "Not there now", true, Act::Source(source.from.clone()));
        if matches!(source.from, From::App(_)) { app_rows.push(row) } else { device_rows.push(row) }
    }
    let mut rows = vec![Row::Title("Applications")];
    rows.append(&mut app_rows);
    rows.append(&mut device_rows);
    rows.push(Row::Line);
    let detail = if output.is_some() { "On" } else { "" };
    rows.push(item("Show as an output in other apps", detail, output.is_some(), Act::Source(From::Output)));
    if DAWS || daw.is_some() {
        let detail = if daw.is_some() { "On" } else { "" };
        rows.push(item("Output in DAWs", detail, daw.is_some(), Act::Source(From::Daw)));
    }
    rows
}

/// The devices a physical bus can play to; without one, those for a new bus.
pub fn outputs(
    layout: &Layout,
    bus: Option<&BusPlace>,
    devices: &[Device],
    label: impl FnOnce() -> String,
) -> Vec<Row> {
    let index = bus.map(|b| b.index);
    let now = bus.and_then(|b| if let Goes::Device(d) = &b.goes { Some(d.as_str()) } else { None });
    let mut rows = vec![];
    let default = Act::Device(index, "default".into());
    let default = item("Default output", "Follows the system", now == Some("default"), default);
    let mut found = now.is_none_or(|n| n == "default");
    for (name, reference, device) in real(devices, false) {
        let chosen = now.is_some_and(|n| n == device.id || n == reference);
        found |= chosen;
        rows.push((device, item(name, "", chosen, Act::Device(index, reference))));
    }
    let mut rows = grouped(rows, false, asio_in_use(layout, index, devices), "Plays to");
    let first = rows.iter().rposition(|r| matches!(r, Row::Title(_))).map_or(0, |title| title + 1);
    rows.insert(first, default);
    if let (Some(now), false) = (now, found) {
        rows.push(item(label(), "Not there now", true, Act::Device(index, now.into())));
    }
    rows
}

fn kilohertz(rate: u32) -> String {
    format!("{} kHz", rate as f32 / 1000.0)
}

/// The size of a block of the main output, in samples of the mixer's rate. Without an output, that's the wanted one.
fn block(sound: Sound, slot: Option<&SlotStatus>) -> u32 {
    let real = slot.filter(|s| s.block > 0 && s.rate > 0);
    real.map_or(sound.buffer, |s| (s.block as f64 * sound.rate as f64 / s.rate as f64).round() as u32)
}

/// What's in use now, in a few words.
pub fn sound_in_use(sound: Sound, status: &Status) -> String {
    let main = status.master.map(|m| &status.buses[m]);
    format!("{}, {} samples", kilohertz(sound.rate), block(sound, main))
}

/// The buffer sizes and sample rates. `main` is the main output's name.
pub fn sound(sound: Sound, status: &Status, main: &str) -> Vec<Row> {
    let mut rows = vec![Row::Title("Buffer")];
    let slot = status.master.map(|m| &status.buses[m]);
    let usual = Sound::default();
    let mut limited = false;
    for buffer in Sound::BUFFERS {
        let new = Sound { buffer, ..sound };
        let text = format!("{buffer} samples");
        // a device may allow only some sizes, or steps between them: a fifth more or less is near enough
        let allowed = slot.filter(|s| s.blocks[1] > 0).is_none_or(|s| {
            let wanted = new.frames_at(s.rate);
            wanted.abs_diff(wanted.clamp(s.blocks[0], s.blocks[1])) * 5 <= wanted
        });
        if !allowed {
            limited = true;
            rows.push(Row::Off { text, detail: format!("Not with {main}") });
            continue;
        }
        let ms = buffer as f32 / sound.rate as f32 * 1000.0;
        let ms = if ms < 9.95 { format!("{ms:.1} ms") } else { format!("{ms:.0} ms") };
        let detail = if buffer == usual.buffer { format!("Usual, {ms}") } else { ms };
        rows.push(item(text, detail, buffer == sound.buffer, Act::Sound(new)));
    }
    rows.push(Row::Note(if limited {
        format!("{main} can't use the other sizes. It takes the nearest one it can.")
    } else {
        "Smaller means less delay, but sound may crackle if the computer is busy.".into()
    }));
    rows.push(Row::Line);
    rows.push(Row::Title("Sample rate"));
    for rate in Sound::RATES {
        let detail = match rate {
            r if r == usual.rate => "Usual",
            r if r > usual.rate => "Uses more CPU",
            _ => "",
        };
        rows.push(item(kilohertz(rate), detail, rate == sound.rate, Act::Sound(Sound { rate, ..sound })));
    }
    rows.push(match &status.cables {
        Some(problem) if sound.rate != usual.rate => Row::Problem(problem.clone()),
        _ => Row::Note("Changing it stops all sound for a moment.".into()),
    });
    rows
}

/// What can be done with an input or a bus.
pub fn strip(layout: &Layout, fader: Fader, label: impl Fn(&SourcePlace) -> String) -> Vec<Row> {
    let mut rows = vec![item("Rename", "", false, Act::Rename)];
    rows.extend(fader.strip().map(|s| Row::Channels(fader, layout.channels(s))));
    let mut what = "input";
    match fader {
        Fader::Bus(b) => {
            what = "bus";
            if let Some(Goes::Virtual { microphone, daw }) = layout.bus(b).map(|b| &b.goes) {
                rows.push(item("Show as a microphone in other apps", "", *microphone, Act::Microphone(!microphone)));
                if DAWS || *daw {
                    rows.push(item("Show as a microphone in DAWs (ASIO)", "", *daw, Act::Daw(!daw)));
                }
            }
        }
        // Windows always plays an application directly
        Fader::Input(i) if cfg!(target_os = "macos") => {
            let sources = layout.input(i).into_iter().flat_map(|i| &i.sources);
            rows.extend(sources.filter(|s| matches!(s.from, From::App(_))).map(|s| {
                item(format!("Also play {} directly", label(s)), "", s.direct, Act::Direct(s.index, !s.direct))
            }));
        }
        _ => {}
    }
    rows.push(item("Duplicate", "", false, Act::Duplicate));
    rows.push(Row::Line);
    rows.push(item(format!("Remove {what}"), "", false, Act::Remove));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use busmix_io::InputPlace;

    fn device(id: &str, name: &str, inputs: u32, own: bool) -> Device {
        Device {
            id: id.into(),
            name: name.into(),
            inputs,
            outputs: if inputs > 0 { 0 } else { 2 },
            stereo_inputs: [0, 1],
            stereo_outputs: [0, 1],
            rate: 48_000,
            default_input: false,
            default_output: false,
            own,
            built_in: false,
            problem: None,
        }
    }
    fn app(id: &str, regular: bool, playing: bool) -> App {
        App { id: id.into(), name: id.to_uppercase(), playing, regular }
    }
    fn layout(inputs: &[&[From]]) -> Layout {
        let mut count = 0;
        let mut source = |from: &From| {
            count += 1;
            SourcePlace { index: count - 1, from: from.clone(), channels: vec![], direct: false }
        };
        let mut input = |(index, all): (usize, &&[From])| {
            let sources = all.iter().map(&mut source).collect();
            InputPlace {
                index,
                id: index.to_string(),
                number: 0,
                name: format!("Input {index}"),
                channels: 2,
                sources,
                plugins: vec![],
            }
        };
        Layout { inputs: inputs.iter().enumerate().map(&mut input).collect(), ..Default::default() }
    }
    fn find(rows: &[Row], wanted: &str) -> Vec<(String, bool, Act)> {
        let item = |r: &Row| match r {
            Row::Item { text, detail, chosen, act } if text == wanted => Some((detail.clone(), *chosen, act.clone())),
            _ => None,
        };
        rows.iter().filter_map(item).collect()
    }
    fn chosen(rows: &[Row]) -> Vec<&str> {
        let text = |r| if let &Row::Item { ref text, chosen: true, .. } = r { Some(text.as_str()) } else { None };
        rows.iter().filter_map(text).collect()
    }

    #[test]
    fn an_input_can_have_several_sources() {
        let app_of = |id: &str| From::App(id.into());
        let layout = layout(&[&[app_of("music"), app_of("gone"), From::Device("Mic".into())], &[app_of("chat")]]);
        let apps =
            [app("music", true, true), app("chat", true, true), app("game", true, true), app("part", false, true)];
        let devices = [
            device("1", "Mic", 1, false),
            device("2", "Twin", 1, false),
            device("3", "Twin", 1, false),
            device("4", "Speakers", 0, false),
            device("5", "Call mic", 1, true),
        ];
        let rows = sources(&layout, 0, &devices, &apps, |s| format!("{:?}", s.from));
        assert_eq!(chosen(&rows), ["MUSIC", "App(\"gone\")", "Mic"]);
        assert_eq!(find(&rows, "CHAT"), [("In Input 1".into(), false, Act::Source(app_of("chat")))]);
        assert_eq!(find(&rows, "GAME")[0].0, "Playing");
        assert!(find(&rows, "PART").is_empty() && find(&rows, "Speakers").is_empty());
        assert!(find(&rows, "Call mic").is_empty(), "our own");
        // two with the same name can only be told apart by ID
        let ids: Vec<_> = find(&rows, "Twin").into_iter().map(|(_, _, act)| act).collect();
        assert_eq!(ids, ["2", "3"].map(|id| Act::Source(From::Device(id.into()))));
        // removed as it was saved, though a name would be used today
        let saved = super::tests::layout(&[&[From::Device("1".into())]]);
        let rows = sources(&saved, 0, &devices, &[], |_| String::new());
        assert_eq!(find(&rows, "Mic"), [(String::new(), true, Act::Source(From::Device("1".into())))]);
    }

    #[test]
    fn a_bus_keeps_a_device_that_is_gone() {
        let bus = |d: &str| BusPlace {
            number: 0,
            index: 3,
            id: "x".into(),
            name: "X".into(),
            channels: 2,
            goes: Goes::Device(d.into()),
            outputs: vec![],
            plugins: vec![],
        };
        let devices = [device("4", "Speakers", 0, false), device("1", "Mic", 1, false)];
        let rows = |d: &str| outputs(&Layout::default(), Some(&bus(d)), &devices, || "Headphones".into());
        assert_eq!(chosen(&rows("Headphones")), ["Headphones"]);
        assert_eq!(chosen(&rows("4")), ["Speakers"]);
        assert_eq!(chosen(&rows("default")), ["Default output"]);
        assert!(find(&rows("4"), "Mic").is_empty());
        let new = outputs(&Layout::default(), None, &devices, String::new);
        assert!(chosen(&new).is_empty());
        assert_eq!(find(&new, "Speakers")[0].2, Act::Device(None, "Speakers".into()));
    }

    #[test]
    fn asio_devices_have_a_group_and_one_is_used_at_a_time() {
        let asio = |id: &str, name: &str, problem: Option<&str>| Device {
            outputs: 2,
            problem: problem.map(Into::into),
            ..device(&format!("asio:{id}"), name, 2, false)
        };
        let devices = [
            asio("1", "UMC", None),
            asio("2", "Card", None),
            asio("3", "Bad", Some("crashed when tried")),
            device("4", "Mic", 1, false),
        ];
        let from = |d: &str| From::Device(d.into());
        let off = |text: &str, detail: &str| Row::Off { text: text.into(), detail: detail.into() };
        let place = layout(&[&[from("UMC")], &[]]);
        let rows = sources(&place, 0, &devices, &[], |_| String::new());
        let start = rows.iter().position(|r| *r == Row::Title("ASIO")).unwrap();
        let expected = [
            item("UMC", "2 in, 2 out", true, Act::Source(from("UMC"))),
            Row::Button { text: "UMC settings".into(), act: Act::Panel("asio:1".into()) },
            off("Card", "One at a time"),
            off("Bad", "Crashed when tried"),
            Row::Break,
            Row::Title("Windows"),
            item("Default input", "", false, Act::Source(from("default"))),
            item("Mic", "1 channel", false, Act::Source(from("Mic"))),
        ];
        assert_eq!(rows[start + 1..][..expected.len()], expected);
        // its outputs are free, and those of others aren't
        let rows = outputs(&place, None, &devices, String::new);
        assert_eq!(find(&rows, "UMC")[0].2, Act::Device(None, "UMC".into()));
        assert!(rows.contains(&off("Card", "One at a time")));
        // the only one that uses it can go to another
        let bus = BusPlace {
            number: 0,
            index: 3,
            id: "x".into(),
            name: "X".into(),
            channels: 2,
            goes: Goes::Device("asio:1".into()),
            outputs: vec![],
            plugins: vec![],
        };
        let place = Layout { buses: vec![bus.clone()], ..Default::default() };
        let rows = outputs(&place, Some(&bus), &devices, String::new);
        assert_eq!((chosen(&rows), find(&rows, "Card").len()), (vec!["UMC"], 1));
        // one that has stopped working stays, so that it can be removed
        let place = layout(&[&[from("Bad")]]);
        let rows = sources(&place, 0, &devices, &[], |_| String::new());
        assert_eq!(find(&rows, "Bad"), [("Crashed when tried".into(), true, Act::Source(from("Bad")))]);
    }

    #[test]
    fn sound_settings_say_what_the_main_output_can_do() {
        let mut status = Status { buses: vec![SlotStatus::default(); 2], ..Default::default() };
        let usual = Sound::default();
        assert_eq!(sound_in_use(usual, &status), "48 kHz, 480 samples");
        let chosen = |rows: &[Row]| -> Vec<String> {
            let on = |r: &Row| matches!(r, Row::Item { chosen: true, .. });
            rows.iter()
                .filter(|r| on(r))
                .map(|r| if let Row::Item { text, .. } = r { text.clone() } else { "".into() })
                .collect()
        };
        let rows = sound(usual, &status, "Speakers");
        assert_eq!(chosen(&rows), ["480 samples", "48 kHz"]);
        assert!(rows.contains(&item("128 samples", "2.7 ms", false, Act::Sound(Sound { buffer: 128, ..usual }))));
        assert!(rows.contains(&item("480 samples", "Usual, 10 ms", true, Act::Sound(usual))));
        let off = |rows: &[Row]| rows.iter().filter(|r| matches!(r, Row::Off { .. })).count();
        assert_eq!(off(&rows), 0);

        // one size only, as often on Windows
        status.master = Some(1);
        (status.buses[1].rate, status.buses[1].block, status.buses[1].blocks) = (48_000, 480, [480, 480]);
        let rows = sound(usual, &status, "Speakers");
        assert_eq!((off(&rows), chosen(&rows)), (3, vec!["480 samples".into(), "48 kHz".into()]));
        assert!(rows.contains(&Row::Off { text: "128 samples".into(), detail: "Not with Speakers".into() }));
        // the usual size is a little longer at 44.1 kHz, which mustn't take it away
        let slow = Sound { rate: 44_100, buffer: 480 };
        assert_eq!(off(&sound(slow, &status, "Speakers")), 3);
        assert_eq!(sound_in_use(slow, &status), "44.1 kHz, 441 samples");
        // steps of 48 from 144 on
        (status.buses[1].block, status.buses[1].blocks) = (144, [144, 480]);
        let small = Sound { buffer: 128, ..usual };
        assert_eq!(off(&sound(small, &status, "Speakers")), 1);
        assert_eq!(sound_in_use(small, &status), "48 kHz, 144 samples");

        status.cables = Some("old driver".into());
        assert!(!sound(usual, &status, "x").contains(&Row::Problem("old driver".into())));
        assert!(sound(slow, &status, "x").contains(&Row::Problem("old driver".into())));
    }
}

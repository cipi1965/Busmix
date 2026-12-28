//! What the lists offer.

use crate::mixer::Fader;
use busmix_io::{App, BusPlace, Device, From, Goes, Layout, SourcePlace};

/// What a click does.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Adds a source to an input, or removes it
    Source(From),
    /// Sets a bus's device; without a bus, adds one
    Device(Option<usize>, String),
    Rename,
    Microphone(bool),
    /// Whether an application is also heard directly
    Direct(usize, bool),
    Duplicate,
    Remove,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Title(&'static str),
    Line,
    Item { text: String, detail: String, chosen: bool, act: Act },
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
    let all: Vec<&Device> =
        devices.iter().filter(|d| !d.own && if input { d.inputs > 0 } else { d.outputs > 0 }).collect();
    all.iter().map(|d| (d.name.as_str(), reference(d, &all), *d)).collect()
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
    device_rows.push(item("Default input", other.unwrap_or_default(), own.is_some(), default));
    for (name, reference, device) in real(devices, true) {
        let is = |f: &From| matches!(f, From::Device(d) if *d == reference || *d == device.id);
        let (own, other) = find(&is);
        // removing takes the source as the setup names it
        let act = Act::Source(own.clone().unwrap_or(From::Device(reference.clone())));
        device_rows.push(item(name, other.unwrap_or_default(), own.is_some(), act));
    }
    let (output, _) = find(&|f| *f == From::Output);
    // what isn't there now stays in the list, so that it can be removed
    for source in left {
        let row = item(label(source), "Not there now", true, Act::Source(source.from.clone()));
        if matches!(source.from, From::App(_)) { app_rows.push(row) } else { device_rows.push(row) }
    }
    let mut rows = vec![Row::Title("Applications")];
    rows.append(&mut app_rows);
    rows.push(Row::Title("Devices"));
    rows.append(&mut device_rows);
    rows.push(Row::Line);
    let detail = if output.is_some() { "On" } else { "" };
    rows.push(item("Show as an output in other apps", detail, output.is_some(), Act::Source(From::Output)));
    rows
}

/// The devices a physical bus can play to; without one, those for a new bus.
pub fn outputs(bus: Option<&BusPlace>, devices: &[Device], label: impl FnOnce() -> String) -> Vec<Row> {
    let index = bus.map(|b| b.index);
    let now = bus.and_then(|b| if let Goes::Device(d) = &b.goes { Some(d.as_str()) } else { None });
    let mut rows = vec![Row::Title("Plays to")];
    let default = Act::Device(index, "default".into());
    rows.push(item("Default output", "Follows the system", now == Some("default"), default));
    let mut found = now.is_none_or(|n| n == "default");
    for (name, reference, device) in real(devices, false) {
        let chosen = now.is_some_and(|n| n == device.id || n == reference);
        found |= chosen;
        rows.push(item(name, "", chosen, Act::Device(index, reference)));
    }
    if let (Some(now), false) = (now, found) {
        rows.push(item(label(), "Not there now", true, Act::Device(index, now.into())));
    }
    rows
}

/// What can be done with an input or a bus.
pub fn strip(layout: &Layout, fader: Fader, label: impl Fn(&SourcePlace) -> String) -> Vec<Row> {
    let mut rows = vec![item("Rename", "", false, Act::Rename)];
    let mut what = "input";
    match fader {
        Fader::Bus(b) => {
            what = "bus";
            if let Some(Goes::Virtual { microphone }) = layout.bus(b).map(|b| &b.goes) {
                rows.push(item("Show as a microphone in other apps", "", *microphone, Act::Microphone(!microphone)));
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
            rate: 48_000,
            default_input: false,
            default_output: false,
            own,
            built_in: false,
        }
    }
    fn app(id: &str, regular: bool, playing: bool) -> App {
        App { id: id.into(), name: id.to_uppercase(), playing, regular }
    }
    fn layout(inputs: &[&[From]]) -> Layout {
        let mut count = 0;
        let mut source = |from: &From| {
            count += 1;
            SourcePlace { index: count - 1, from: from.clone(), direct: false }
        };
        let mut input = |(index, all): (usize, &&[From])| {
            let sources = all.iter().map(&mut source).collect();
            InputPlace { index, id: index.to_string(), name: format!("Input {index}"), sources }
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
        let bus = |d: &str| BusPlace { index: 3, id: "x".into(), name: "X".into(), goes: Goes::Device(d.into()) };
        let devices = [device("4", "Speakers", 0, false), device("1", "Mic", 1, false)];
        let rows = |d: &str| outputs(Some(&bus(d)), &devices, || "Headphones".into());
        assert_eq!(chosen(&rows("Headphones")), ["Headphones"]);
        assert_eq!(chosen(&rows("4")), ["Speakers"]);
        assert_eq!(chosen(&rows("default")), ["Default output"]);
        assert!(find(&rows("4"), "Mic").is_empty());
        let new = outputs(None, &devices, String::new);
        assert!(chosen(&new).is_empty());
        assert_eq!(find(&new, "Speakers")[0].2, Act::Device(None, "Speakers".into()));
    }
}

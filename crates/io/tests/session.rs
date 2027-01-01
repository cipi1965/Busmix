//! Sessions with devices that come and go. Everything played is silent.

use busmix_io::engine::{Cell, Downmix, Grid, Matrix, Mix};
use busmix_io::{
    Bus, Config, Crossing, FileKind, Format, From, Goes, Input, Measure, Recorder, Session, SlotStatus, Sound, Source,
    Strip, new_id,
};
use std::time::{Duration, Instant};

fn until(session: &Session, what: &str, ready: impl Fn(&Session) -> bool) {
    let started = Instant::now();
    while !ready(session) {
        assert!(started.elapsed() < Duration::from_secs(10), "{what}: {:#?}", session.status());
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn running(s: &SlotStatus) -> bool {
    s.problem.is_none() && s.frames > 0
}

/// An input for each list of sources, all to the first bus, and buses with nothing behind them.
fn setup(inputs: &[&str], buses: &[&str]) -> Config {
    let input = |(i, sources): (usize, &&str)| {
        format!("[[input]]\nid = \"i{i}\"\nname = \"Input {i}\"\nto = [\"b0\"]\nsource = [{sources}]\n")
    };
    let bus = |(i, more): (usize, &&str)| format!("[[bus]]\nid = \"b{i}\"\nname = \"Bus {i}\"\n{more}\n");
    let inputs: String = inputs.iter().enumerate().map(input).collect();
    Config::parse(&(inputs + &buses.iter().enumerate().map(bus).collect::<String>())).unwrap()
}
const TONE: &str = "{ from = { tone = 440.0 } }";
/// How loud the tone is
const LEVEL: f32 = 0.1;

/// The next peak of a bus, once whatever changed has been heard.
fn peak(session: &Session, bus: usize) -> f32 {
    std::thread::sleep(Duration::from_millis(150));
    session.controls().buses[bus].level.take_peaks();
    std::thread::sleep(Duration::from_millis(50));
    session.controls().buses[bus].level.take_peaks()[0]
}
fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.004
}

#[test]
fn the_mixer_runs_without_any_output() {
    let session = Session::start(&setup(&[TONE], &["", "gain = -20.0"]), None).unwrap();
    until(&session, "the tone arrives", |s| near(peak(s, 0), LEVEL));
    let status = session.status();
    assert_eq!(status.master, None);
    assert!(status.buses.iter().all(|b| b.unused));
    session.remove_source(session.layout().inputs[0].sources[0].index);
    until(&session, "the source ends", |s| s.status().sources[0].unused);
    assert_eq!(peak(&session, 0), 0.0);
}

#[test]
fn everything_can_change_while_it_runs() {
    let session = Session::start(&setup(&[TONE], &["", "to = [\"b0\"]"]), None).unwrap();
    until(&session, "the tone arrives", |s| near(peak(s, 0), LEVEL));

    // a second source in the same input
    let tone = |hz| Source { gain: -6.0206, ..Source::new(From::Tone(hz)) };
    let second = session.add_source(0, &tone(1000.0)).unwrap();
    until(&session, "both sources are heard", |s| near(peak(s, 0), LEVEL * 1.5));
    session.remove_source(second);
    until(&session, "one is left", |s| near(peak(s, 0), LEVEL));

    // another input, through another bus
    let bus = Bus { to: vec!["b1".into()], ..Bus::new(new_id(), "New".into()) };
    let new = session.add_bus(&bus).unwrap();
    assert!(!session.controls().send_bus(0, new, true), "b1 goes to b0");
    // of another pitch: two of the same would add up or cancel, as chance has it
    let sources = vec![Source::new(From::Tone(1310.0))];
    let input = Input { to: vec![bus.id.clone()], id: new_id(), sources, ..session.config().inputs[0].clone() };
    let added = session.add_input(&input).unwrap();
    until(&session, "it goes all the way", |s| near(peak(s, 0), LEVEL * 2.0) && near(peak(s, new), LEVEL));

    // names
    session.rename_bus(new, " Stream ").unwrap();
    session.rename_input(added, "Guitar").unwrap();
    assert!(session.rename_bus(new, "").is_err());
    let layout = session.layout();
    assert_eq!((&*layout.bus(new).unwrap().name, &*layout.input(added).unwrap().name), ("Stream", "Guitar"));
    assert_eq!(layout.free_name("Stream"), "Stream 2");

    // a copy gets and sends the same
    let copy = session.duplicate_bus(new).unwrap();
    until(&session, "the copy sounds too", |s| near(peak(s, copy), LEVEL) && near(peak(s, 0), LEVEL * 3.0));
    assert_eq!(session.layout().bus(copy).unwrap().name, "Stream 2");
    session.controls().inputs[added].solo.store(true, std::sync::atomic::Ordering::Relaxed);
    let twin = session.duplicate_input(added).unwrap();
    assert!(session.controls().inputs[twin].routed(copy) && session.controls().inputs[twin].routed(new));

    let saved = session.config();
    assert_eq!(saved.check(), Ok(()));
    assert_eq!(saved.buses.len(), 4);
    assert_ne!(saved.buses[2].id, saved.buses[3].id);
    // both had solo, which must not outlive them
    session.remove_input(added);
    session.remove_input(twin);
    session.remove_bus(new);
    session.remove_bus(copy);
    until(&session, "all is as before", |s| near(peak(s, 0), LEVEL));
    assert_eq!(session.config(), setup(&[TONE], &["", "to = [\"b0\"]"]));
}

#[test]
fn routes_keep_their_levels() {
    let mut config = setup(&[TONE], &["", "to = [\"b0\"]\nlevels = { b0 = -6.0 }"]);
    config.inputs[0].to = vec!["b1".into()];
    config.inputs[0].levels = [("b0".to_owned(), -20.0), ("b1".to_owned(), -6.0)].into();
    let session = Session::start(&config, None).unwrap();
    until(&session, "it's quieter", |s| near(peak(s, 1), LEVEL * 0.501) && near(peak(s, 0), LEVEL * 0.251));
    assert_eq!(session.config(), config, "also of a route that's off");
    let copy = session.duplicate_bus(0).unwrap();
    let controls = session.controls();
    assert_eq!(controls.buses[1].routes.db(copy).round(), -6.0);
    assert_eq!(controls.inputs[0].routes.db(copy).round(), -20.0);
    let twin = session.duplicate_input(0).unwrap();
    assert_eq!(controls.inputs[twin].routes.db(1).round(), -6.0);
    session.remove_bus(1);
    assert_eq!(session.config().inputs[0].levels.len(), 2, "those of the bus and its copy");
    assert_eq!(session.config().check(), Ok(()));
}

#[test]
fn rate_and_buffer_change_while_it_runs() {
    let session = Session::start(&setup(&[TONE, TONE], &["gain = -6.0206", "to = [\"b0\"]"]), None).unwrap();
    session.remove_input(1);
    until(&session, "the tone arrives", |s| near(peak(s, 0), LEVEL / 2.0));
    for (rate, buffer) in [(96_000, 480), (44_100, 128), (44_100, 1024), (48_000, 256)] {
        let sound = Sound { rate, buffer };
        session.set_sound(sound).unwrap();
        until(&session, "the source runs at the new rate", |s| s.status().sources[0].rate == rate);
        // faders and routes are as before
        until(&session, "the tone returns", |s| near(peak(s, 0), LEVEL / 2.0));
        assert_eq!(session.config().sound, sound);
        // added later
        let second = session.add_source(0, &Source::new(From::Tone(1000.0))).unwrap();
        until(&session, "so do new ones", |s| near(peak(s, 0), LEVEL));
        assert_eq!(session.status().sources[second].rate, rate);
        session.remove_source(second);
        until(&session, "one is left", |s| near(peak(s, 0), LEVEL / 2.0));
    }
    for bad in [Sound { rate: 22_050, buffer: 480 }, Sound { rate: 48_000, buffer: 0 }] {
        assert!(session.set_sound(bad).is_err());
    }
    // as fast as anyone can click
    for n in 0..30 {
        let sound = Sound { rate: Sound::RATES[n % 3], buffer: Sound::BUFFERS[n % Sound::BUFFERS.len()] };
        session.set_sound(sound).unwrap();
        std::thread::sleep(Duration::from_millis(3));
    }
    until(&session, "the last one counts", |s| s.status().sources[0].rate == Sound::RATES[29 % 3]);
    until(&session, "and it still runs", |s| near(peak(s, 0), LEVEL / 2.0));
}

#[test]
fn there_is_room_for_many() {
    let session = Session::start(&Config::default(), None).unwrap();
    let bus = |n: usize| Bus {
        to: (n > 0).then(|| format!("b{}", n - 1)).into_iter().collect(),
        ..Bus::new(format!("b{n}"), format!("Bus {n}"))
    };
    for round in 0..3 {
        let all: Vec<_> = (0..64).map(|n| session.add_bus(&bus(n)).unwrap()).collect();
        assert!(session.add_bus(&bus(99)).unwrap_err().contains("64"));
        // through all of them in one block
        let input = Input {
            to: vec!["b63".into()],
            sources: vec![Source::new(From::Tone(440.0))],
            ..Input::new("tone".into(), "Tone".into())
        };
        let input = session.add_input(&input).unwrap();
        until(&session, &format!("round {round}"), |s| near(peak(s, all[0]), LEVEL));
        session.remove_input(input);
        all.into_iter().rev().for_each(|b| session.remove_bus(b));
        assert_eq!(session.config(), Config::default());
    }
}

#[test]
fn strips_get_wider_and_grids_change() {
    let session = Session::start(&setup(&[TONE], &["", "to = [\"b0\"]"]), None).unwrap();
    until(&session, "the tone arrives", |s| near(peak(s, 0), LEVEL));
    let c = session.controls().clone();
    let peaks = |bus: usize| {
        c.buses[bus].level.take_peaks();
        std::thread::sleep(Duration::from_millis(50));
        c.buses[bus].level.take_peaks().map(|p| (p / LEVEL * 10.0).round() / 10.0)
    };
    session.set_channels(Strip::Input(0), 8).unwrap();
    session.set_channels(Strip::Bus(0), 6).unwrap();
    until(&session, "a source with 2 fills the first 2", |_| peaks(0) == [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let mut grid = Grid::default();
    grid.set(0, 5, Cell { on: true, db: 0.0 });
    grid.set(1, 2, Cell { on: true, db: -6.0 });
    c.inputs[0].routes.set_grid(0, Some(grid));
    until(&session, "they go elsewhere", |_| peaks(0) == [0.0, 0.0, 0.5, 0.0, 0.0, 1.0, 0.0, 0.0]);
    let saved = session.config();
    assert_eq!(saved.inputs[0].grids["b0"], [Crossing(1, 6, 0.0), Crossing(2, 3, -6.0)]);
    assert_eq!((saved.inputs[0].channels, saved.buses[0].channels, saved.buses[1].channels), (8, 6, 2));
    let text = toml::to_string(&saved).unwrap();
    assert_eq!(Config::parse(&text).unwrap(), saved, "{text}");
    let copy = session.duplicate_bus(0).unwrap();
    assert_eq!(c.inputs[0].routes.grid(copy), Some(grid));
    until(&session, "so does its copy", |_| peaks(copy) == [0.0, 0.0, 0.5, 0.0, 0.0, 1.0, 0.0, 0.0]);
    // started again with it
    let again = Session::start(&saved, None).unwrap();
    assert_eq!(again.config(), saved);
    drop(again);
    // other channels: as usual again, but only where it was
    session.set_channels(Strip::Bus(0), 2).unwrap();
    until(&session, "as before", |_| peaks(0) == [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    assert!(c.inputs[0].routes.grid(0).is_none() && c.inputs[0].routes.grid(copy).is_some());
    for bad in [0, 3, 10] {
        assert!(session.set_channels(Strip::Bus(0), bad).is_err());
    }
    let source = session.layout().inputs[0].sources[0].index;
    assert!(session.set_source_channels(source, &[3, 3]).is_err());
    assert!(session.set_source_channels(source, &[0]).is_err());
    session.set_source_channels(source, &[2, 5]).unwrap();
    until(&session, "what isn't there is said", |s| {
        s.status().sources[source].problem.as_deref() == Some("the device has no input 5")
    });
    until(&session, "and silent", |_| peaks(0)[..2] == [1.0, 0.0]);
    session.set_source_channels(source, &[1]).unwrap();
    until(&session, "one is for both sides", |s| {
        peaks(0)[..2] == [1.0, 1.0] && s.status().sources[source].problem.is_none()
    });
    assert_eq!(session.status().sources[source].opened, 1, "it ran all the time");
}

#[test]
fn strips_can_be_mono() {
    let session = Session::start(&setup(&[TONE], &["", "to = [\"b0\"]"]), None).unwrap();
    let (input, bus) = (Strip::Input(0), Strip::Bus(0));
    let c = session.controls().clone();
    let peaks = |bus: usize| {
        c.buses[bus].level.take_peaks();
        std::thread::sleep(Duration::from_millis(50));
        c.buses[bus].level.take_peaks().map(|p| (p / LEVEL * 10.0).round() / 10.0)
    };
    let one = |left: f32, right: f32| [left, right, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    until(&session, "the tone arrives", |_| peaks(0) == one(1.0, 1.0));
    let source = session.layout().inputs[0].sources[0].index;
    session.set_source_channels(source, &[1, 5]).unwrap();
    until(&session, "only the left one", |_| peaks(0) == one(1.0, 0.0));
    session.set_channels(input, 1).unwrap();
    assert_eq!(session.layout().inputs[0].sources[0].channels, [1, 5], "two can still be mixed into one");
    until(&session, "half of it on both sides", |_| peaks(0) == one(0.5, 0.5));
    session.set_source_channels(source, &[1]).unwrap();
    until(&session, "one is as loud as it is", |_| peaks(0) == one(1.0, 1.0));
    // to one side
    let layout = session.layout();
    layout.set_cell(&c, input, 0, (0, 1), Cell { on: false, db: 0.0 });
    until(&session, "only on the left", |_| peaks(0) == one(1.0, 0.0));
    assert_eq!(session.config().inputs[0].grids["b0"], [Crossing(1, 1, 0.0)]);
    session.set_channels(bus, 1).unwrap();
    until(&session, "one into one", |_| peaks(0) == one(1.0, 1.0));
    session.set_channels(input, 2).unwrap();
    until(&session, "two into one", |_| peaks(0) == one(1.0, 1.0));
    session.set_channels(Strip::Bus(1), 6).unwrap();
    assert!(session.set_mix(bus, 1, Mix::Surround).is_ok() && session.set_mix(input, 0, Mix::Surround).is_err());

    session.set_channels(input, 1).unwrap();
    let saved = session.config();
    assert_eq!((saved.inputs[0].channels, saved.buses[0].channels), (1, 1));
    let text = toml::to_string(&saved).unwrap();
    assert_eq!(Config::parse(&text).unwrap(), saved, "{text}");
    assert_eq!(Session::start(&saved, None).unwrap().config(), saved);
}

#[test]
fn stereo_becomes_surround_and_back() {
    let session = Session::start(&setup(&[TONE], &["channels = 6\nto = [\"b1\"]", "device = \"busmix-none\""]), None);
    let session = session.unwrap();
    let c = session.controls().clone();
    let peaks = |bus: usize| {
        c.buses[bus].level.take_peaks();
        std::thread::sleep(Duration::from_millis(50));
        c.buses[bus].level.take_peaks().map(|p| (p / LEVEL * 10.0).round() / 10.0)
    };
    let (tone, wide) = (Strip::Input(0), Strip::Bus(0));
    until(&session, "only the front has it", |_| peaks(0) == [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    // the tone is in the middle: all of it is in the centre, 3 dB louder than each side was
    session.set_mix(tone, 0, Mix::Surround).unwrap();
    c.inputs[0].routes.set_centre(0, 100);
    until(&session, "the centre has it", |_| peaks(0) == [0.0, 0.0, 1.4, 0.0, 0.0, 0.0, 0.0, 0.0]);
    until(&session, "and both sides have it again", |_| peaks(1)[..3] == [1.0, 1.0, 0.0]);
    session.set_mix(wide, 1, Mix::Adaptive).unwrap();
    until(&session, "so they have", |_| peaks(1)[..3] == [1.0, 1.0, 0.0]);
    assert!(session.set_mix(tone, 1, Mix::Surround).is_err() && session.set_mix(wide, 1, Mix::Surround).is_err());

    // a level that's as at first isn't kept
    let set = |db| session.layout().set_cell(&c, tone, 0, (2, 2), Cell { on: true, db });
    set(-6.0);
    session.set_adaptive(1, true);
    let saved = session.config();
    assert_eq!(saved.inputs[0].grids["b0"].len(), 5);
    assert_eq!((saved.inputs[0].mixes.len(), saved.buses[0].mixes.len(), saved.buses[1].adaptive), (1, 1, true));
    assert_eq!(Config::parse(&toml::to_string(&saved).unwrap()).unwrap(), saved);
    let again = Session::start(&saved, None).unwrap();
    assert_eq!(again.config(), saved);
    drop(again);
    set(0.0);
    assert!(session.config().inputs[0].grids.is_empty());
    let copy = session.duplicate_bus(0).unwrap();
    let routes = &c.inputs[0].routes;
    assert_eq!((routes.mix(copy), routes.centre(copy)), (Mix::Surround, 100));

    // another rate, and it's still there
    session.set_sound(Sound { rate: 96_000, buffer: 256 }).unwrap();
    until(&session, "at the new rate too", |_| peaks(0) == [0.0, 0.0, 1.4, 0.0, 0.0, 0.0, 0.0, 0.0]);
    session.set_mix(tone, 0, Mix::Plain).unwrap();
    until(&session, "as before", |_| peaks(0) == [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    // with other channels there's nothing of it
    session.set_channels(Strip::Bus(copy), 2).unwrap();
    assert_eq!((routes.mix(copy), routes.centre(copy)), (Mix::Plain, 70));
}

#[test]
fn levels_for_fewer_channels_can_be_chosen() {
    let device = "channels = 6\ndevice = \"busmix-none\"";
    let session = Session::start(&setup(&[TONE], &[device, ""]), None).unwrap();
    session.set_channels(Strip::Input(0), 6).unwrap();
    let (c, layout) = (session.controls().clone(), session.layout());
    let (film, two) = (Strip::Input(0), &[1, 2][..]);
    assert_eq!(layout.downmix(&c, film, 1), Some(Downmix::Film));
    c.inputs[0].routes.set_grid(1, Some(Downmix::Standard.grid(6, 2)));
    assert_eq!(layout.downmix(&c, film, 1), Some(Downmix::Standard));
    layout.set_cell(&c, film, 1, (0, 1), Cell { on: true, db: -20.0 });
    assert_eq!(layout.downmix(&c, film, 1), None);

    for levels in [Downmix::Standard, Downmix::ClearVoices, Downmix::Film] {
        layout.set_output_downmix(&c, 0, two, levels);
        assert_eq!(layout.output_downmix(&c, 0, two), Some(levels));
    }
    assert!(c.buses[0].outputs.get().is_none(), "the usual one is no matrix at all");
    layout.set_output_cell(&c, 0, two, (0, 1), Cell { on: true, db: -20.0 });
    assert_eq!(layout.output_downmix(&c, 0, two), None);
}

#[test]
fn a_bus_keeps_its_matrix() {
    // the device isn't there, which changes nothing about it
    let device = "device = \"busmix-none\"\nmatrix = [[1, 5, -6.0], [2, 6, 0.0]]";
    let session = Session::start(&setup(&[TONE], &[device]), None).unwrap();
    let c = session.controls().clone();
    let matrix = |bus: usize| c.buses[bus].outputs.get();
    let cells = |m: Matrix| m.on().map(|(i, j, c)| (i, j, c.db)).collect::<Vec<_>>();
    assert_eq!(cells(matrix(0).unwrap()), [(0, 4, -6.0), (1, 5, 0.0)]);
    let saved = session.config();
    assert_eq!(saved.buses[0].matrix.as_deref().unwrap(), [Crossing(1, 5, -6.0), Crossing(2, 6, 0.0)]);
    assert_eq!(Config::parse(&toml::to_string(&saved).unwrap()).unwrap(), saved);
    let copy = session.duplicate_bus(0).unwrap();
    assert_eq!(matrix(copy), matrix(0));

    // the usual one is again no matrix at all
    let set = |at, on, db| session.layout().set_output_cell(&c, copy, &[1, 2], at, Cell { on, db });
    for (at, on, db) in [((0, 4), false, -6.0), ((1, 5), false, 0.0), ((0, 0), true, 0.0)] {
        set(at, on, db);
        assert!(matrix(copy).is_some());
    }
    set((1, 1), true, 0.0);
    assert!(matrix(copy).is_none() && matrix(0).is_some());

    // another width or device has others
    set((1, 0), true, -3.0);
    session.set_channels(Strip::Bus(copy), 4).unwrap();
    assert!(matrix(copy).is_none());
    set((3, 9), true, -3.0);
    session.set_goes(copy, Goes::Device("busmix-other".into()));
    assert!(matrix(copy).is_none());
    session.set_bus_outputs(0, &[3, 4]).unwrap();
    assert_eq!((matrix(0), &session.config().buses[0].outputs[..]), (None, &[3, 4][..]));
}

#[test]
fn a_saved_setup_comes_back_the_same() {
    let sources = format!("{TONE}, {{ from = {{ app = \"no-such-app\" }}, gain = -8.7, direct = true }}");
    let mut config = setup(&["", &sources], &["mute = true\nto = [\"b2\"]", "device = \"nothing\"", ""]);
    config.sound = Sound { rate: 96_000, buffer: 256 };
    config.buffers = [("nothing".to_owned(), 64)].into();
    let input = &mut config.inputs[1];
    (input.gate.on, input.gate.threshold) = (true, -52.3);
    (input.equalizer.cutting, input.equalizer.cut, input.equalizer.high_gain) = (true, 120.0, -2.5);
    let equalizer = &mut input.equalizer;
    (equalizer.cut_steep, equalizer.low_bell, equalizer.high_on) = (true, true, false);
    (equalizer.low_q, equalizer.low_mid, equalizer.low_mid_gain) = (1.4, 380.0, -4.0);
    (equalizer.high_cutting, equalizer.high_cut) = (true, 15_500.0);
    (input.compressor.on, input.compressor.ratio, input.compressor.makeup) = (true, 4.5, 3.1);
    (input.noise.on, input.noise.amount) = (true, 25.0);
    (input.ducking.on, input.ducking.range, input.ducking.hold) = (true, 18.0, 700.0);
    // one before it and one after it
    input.ducking.acts_on = Some(vec!["b0".into(), "b2".into()]);
    input.ducking.listens_to = vec!["i0".into()];
    config.inputs[0].ducking.listens_to = vec!["i1".into()];
    let bus = &mut config.buses[2];
    (bus.ducking.on, bus.ducking.listens_to) = (true, vec!["i0".into(), "i1".into()]);
    (bus.noise.on, bus.noise.amount) = (true, 30.0);
    (bus.equalizer.on, bus.equalizer.low_gain) = (true, 2.5);
    (bus.compressor.on, bus.compressor.threshold) = (true, -31.2);
    (bus.limiter.on, bus.limiter.ceiling, bus.limiter.release) = (true, -3.5, 80.0);
    let session = Session::start(&config, None).unwrap();
    assert_eq!(session.config(), config);
    let copy = session.duplicate_input(1).unwrap();
    assert_eq!(session.config().inputs[2].compressor, config.inputs[1].compressor);
    assert_eq!(session.config().inputs[2].ducking, config.inputs[1].ducking);
    session.remove_input(copy);
    let again = Config::parse(&toml::to_string(&session.config()).unwrap()).unwrap();
    assert_eq!(again, config);
    until(&session, "names are known", |s| s.status().sources[1].name == "no-such-app");
}

#[test]
fn a_missing_device_is_reported_and_harms_nothing() {
    let missing = ["{ from = { device = \"nothing\" } }", "{ from = { app = \"no-such-app\" } }"];
    let config = setup(&[TONE, missing[0], missing[1]], &["device = \"nothing\""]);
    let session = Session::start(&config, None).unwrap();
    until(&session, "problems are reported", |s| {
        let s = s.status();
        s.sources[1].problem.is_some() && s.sources[2].problem.is_some() && s.buses[0].problem.is_some()
    });
    until(&session, "the tone still runs", |s| running(&s.status().sources[0]));
}

/// Needs an output device; plays only silence to it.
#[cfg(target_os = "macos")]
mod unplugging {
    use super::*;
    use busmix_io::DetourPlace;
    use busmix_io::platform;
    use objc2_core_audio::*;
    use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFString, CFType};
    use std::ptr::NonNull;

    /// A device that can be unplugged: an aggregate of the default output, which only this program sees.
    struct Fake(AudioObjectID);
    impl Fake {
        fn plug_in(uid: &str) -> Self {
            Self::of(uid, |d| d.default_output)
        }
        /// One with inputs too, like an audio interface.
        fn interface(uid: &str) -> Self {
            Self::of(uid, |d| d.default_output || d.default_input)
        }
        fn of(uid: &str, parts: impl Fn(&busmix_io::Device) -> bool) -> Self {
            let mut real: Vec<_> = platform::devices().unwrap().into_iter().filter(|d| parts(d)).collect();
            // the first one has the clock
            real.sort_by_key(|d| !d.default_output);
            assert!(real.first().is_some_and(|d| d.default_output), "no output device");
            let text = |s: &str| CFString::from_str(s);
            let dictionary = |items: &[(&std::ffi::CStr, &CFType)]| {
                let keys: Vec<_> = items.iter().map(|(k, _)| text(k.to_str().unwrap())).collect();
                let keys: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
                let values: Vec<&CFType> = items.iter().map(|(_, v)| *v).collect();
                CFDictionary::from_slices(&keys, &values)
            };
            let uid = text(uid);
            let parts: Vec<_> = real.iter().map(|d| dictionary(&[(kAudioSubDeviceUIDKey, &text(&d.id))])).collect();
            let parts = CFArray::from_objects(&parts.iter().map(|p| &**p).collect::<Vec<_>>());
            let all = dictionary(&[
                (kAudioAggregateDeviceUIDKey, &uid),
                (kAudioAggregateDeviceNameKey, &uid),
                (kAudioAggregateDeviceIsPrivateKey, CFBoolean::new(true)),
                (kAudioAggregateDeviceSubDeviceListKey, &parts),
            ]);
            let mut id = 0;
            let status = unsafe { AudioHardwareCreateAggregateDevice(all.as_opaque(), NonNull::from(&mut id)) };
            assert_eq!(status, 0);
            Self(id)
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            unsafe { AudioHardwareDestroyAggregateDevice(self.0) };
        }
    }

    #[test]
    #[ignore = "opens the Mac's default output (silently)"]
    fn outputs_reconnect_and_hand_over_the_clock() {
        let one = Fake::plug_in("busmix-test-1");
        let _two = Fake::plug_in("busmix-test-2");
        let bus = |n| format!("device = \"busmix-test-{n}\"\nmute = true");
        let session = Session::start(&setup(&[TONE], &[&bus(1), &bus(2)]), None).unwrap();
        let both = |s: &Session| running(&s.status().buses[0]) && running(&s.status().buses[1]);
        until(&session, "both outputs run", |s| both(s) && s.status().master == Some(0));

        drop(one);
        until(&session, "A2 becomes the clock", |s| {
            let s = s.status();
            s.master == Some(1) && running(&s.buses[1]) && s.buses[0].problem.is_some()
        });
        // the input's audio keeps moving
        session.controls().sources[0].take_peaks();
        std::thread::sleep(Duration::from_millis(300));
        assert!(session.controls().sources[0].take_peaks()[0] > 0.09);

        let _one = Fake::plug_in("busmix-test-1");
        until(&session, "A1 returns", |s| both(s) && s.status().buses[0].opened == 2);
        assert_eq!(session.status().master, Some(1), "it doesn't interrupt A2 to take the clock back");
        let before = session.status();
        std::thread::sleep(Duration::from_secs(4));
        let after = session.status();
        for (b, a) in before.sources.iter().chain(&before.buses).zip(after.sources.iter().chain(&after.buses)) {
            assert_eq!(b.glitches, a.glitches, "{a:?}");
        }
    }

    /// How long the others hear nothing while devices come and go: cargo test -p busmix-io --features probe
    #[cfg(feature = "probe")]
    #[test]
    #[ignore = "opens the Mac's default output (silently)"]
    fn others_play_on_while_devices_come_and_go() {
        use busmix_io::probe::HEARD;
        let pause = |ms| std::thread::sleep(Duration::from_millis(ms));
        // what a device was given: the longest silence in ms, and how many samples don't go on with the tone
        let heard = |device: &Fake| {
            let all = HEARD.lock().unwrap().replace(vec![]).unwrap_or_default();
            let blocks: Vec<_> = all.iter().filter(|b| b.device == device.0).collect();
            let k = 2.0 * (440.0 / 48_000.0 * std::f32::consts::TAU).cos();
            let (mut last, mut longest, mut jumps, mut a, mut b) = (None, 0.0f64, 0, 0.0, 0.0);
            for block in &blocks {
                for (i, x) in block.samples.iter().enumerate() {
                    let at = block.at_ns as f64 / 1e6 + i as f64 / 48.0;
                    if x.abs() > 0.002 {
                        longest = longest.max(at - last.replace(at).unwrap_or(at));
                    }
                    jumps += ((k * b - a - x).abs() > 0.001) as usize;
                    (a, b) = (b, *x);
                }
            }
            assert!(blocks.len() > 50, "it hardly ran");
            (longest, jumps)
        };
        let steady = |what: &str, (silence, jumps): (f64, usize)| {
            println!("{what}: silent for {silence:.2} ms, {jumps} jumps");
            // two are where listening began
            assert!(silence < 3.0 && jumps <= 2, "{what}: silent for {silence} ms, {jumps} jumps");
        };
        // the main output's, and that of others
        for (main, buffer) in [(480, 480), (128, 128), (64, 480)] {
            let one = Fake::plug_in("busmix-test-20");
            let two = Fake::plug_in("busmix-test-21");
            let bus = |n| format!("device = \"busmix-test-{n}\"");
            let mut config = setup(&[TONE], &[&bus(20), &bus(21)]);
            config.inputs[0].to.push("b1".into());
            config.main = Some("b0".into());
            config.sound.buffer = buffer;
            config.buffers = [("busmix-test-20".to_owned(), main)].into();
            let straight =
                |s: &Session, bus: usize| s.status().master == Some(bus) && s.status().buses[bus].delay_ms == 0.0;
            let buffer = format!("{main} and {buffer}");
            *HEARD.lock().unwrap() = Some(vec![]);
            let session = Session::start(&config, None).unwrap();
            let both = |s: &Session| running(&s.status().buses[0]) && running(&s.status().buses[1]);
            until(&session, "both run", |s| both(s) && straight(s, 0));
            pause(1500);
            heard(&two);
            pause(1500);
            steady(&format!("{buffer}: nothing changes"), heard(&two));
            drop(one);
            until(&session, "the other is the clock", |s| straight(s, 1));
            pause(1500);
            steady(&format!("{buffer}: the main output leaves"), heard(&two));
            let one = Fake::plug_in("busmix-test-20");
            until(&session, "it returns", |s| both(s) && straight(s, 0));
            pause(1500);
            steady(&format!("{buffer}: the main output returns"), heard(&two));
            pause(1000);
            heard(&one);
            drop(two);
            pause(1500);
            steady(&format!("{buffer}: another leaves"), heard(&one));
            let _two = Fake::plug_in("busmix-test-21");
            until(&session, "it returns too", both);
            pause(1000);
            steady(&format!("{buffer}: another returns"), heard(&one));
        }
        *HEARD.lock().unwrap() = None;
    }

    /// An input of the main output's device, which has to change with it
    #[cfg(feature = "probe")]
    #[test]
    #[ignore = "opens the Mac's default input and output (silently)"]
    fn an_input_plays_on_while_its_device_hands_over() {
        use busmix_io::probe::HEARD;
        let (one, two) = (Fake::interface("busmix-test-23"), Fake::plug_in("busmix-test-24"));
        let source = "{ from = { device = \"busmix-test-23\" } }";
        let bus = |n| format!("device = \"busmix-test-{n}\"");
        let mut config = setup(&[source], &[&bus(23), &bus(24)]);
        config.inputs[0].to.push("b1".into());
        config.main = Some("b0".into());
        *HEARD.lock().unwrap() = Some(vec![]);
        let session = Session::start(&config, None).unwrap();
        for (n, (main, direct)) in [(0, true), (1, false), (0, true), (1, false)].into_iter().enumerate() {
            HEARD.lock().unwrap().replace(vec![]);
            session.set_main(Some(main)).unwrap();
            until(&session, "it's the clock, and the input has what it should", |s| {
                let s = s.status();
                s.master == Some(main) && running(&s.sources[0]) && (s.sources[0].delay_ms == 0.0) == direct
            });
            std::thread::sleep(Duration::from_millis(700));
            let all = HEARD.lock().unwrap().replace(vec![]).unwrap();
            for device in [&one, &two] {
                // a microphone always has some noise
                let samples = all.iter().filter(|b| b.device == device.0).flat_map(|b| &b.samples);
                let (mut now, mut longest) = (0, 0);
                for x in samples {
                    now = if *x == 0.0 { now + 1 } else { 0 };
                    longest = longest.max(now);
                }
                println!("to {main}: nothing for {:.1} ms at most", longest as f64 / 48.0);
                assert!(n == 0 || longest < 48);
            }
        }
        *HEARD.lock().unwrap() = None;
    }

    /// What an application plays, while it starts and ends other processes that play.
    #[cfg(feature = "probe")]
    #[test]
    #[ignore = "records what a program plays (nobody hears it), which the Mac has to allow"]
    fn an_application_is_recorded_without_a_pause() {
        use busmix_io::probe::HEARD;
        use std::process::{Child, Command};
        struct Player(Child);
        impl Drop for Player {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let folder = std::env::temp_dir().join(format!("busmix-app-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        // it begins once it's recorded, which mutes it
        let file = |name: &str, level: f64| {
            let sample = |i: u32| match i {
                0..192_000 => 0,
                _ => ((i as f64 * 440.0 / 48_000.0 * std::f64::consts::TAU).sin() * level * 32_767.0) as i16,
            };
            let samples: Vec<u8> = (0..48_000 * 30).flat_map(|i| sample(i).to_le_bytes()).collect();
            let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
            wav.extend([48_000u32, 96_000].iter().flat_map(|n| n.to_le_bytes()));
            wav.extend(b"\x02\0\x10\0data");
            wav.extend((samples.len() as u32).to_le_bytes());
            wav.extend(samples);
            let size = (wav.len() as u32 - 8).to_le_bytes();
            wav[4..8].copy_from_slice(&size);
            let file = folder.join(name);
            std::fs::write(&file, wav).unwrap();
            file
        };
        let (tone, nothing) = (file("tone.wav", 0.05), file("nothing.wav", 0.0));
        let play = |file| Player(Command::new("afplay").arg(file).spawn().unwrap());
        let first = play(&tone);
        std::thread::sleep(Duration::from_millis(500));
        let one = Fake::plug_in("busmix-test-22");
        let source = "{ from = { app = \"afplay\" } }";
        *HEARD.lock().unwrap() = Some(vec![]);
        let session = Session::start(&setup(&[source], &["device = \"busmix-test-22\""]), None).unwrap();
        until(&session, "both run", |s| running(&s.status().sources[0]) && running(&s.status().buses[0]));
        std::thread::sleep(Duration::from_secs(5));
        let silence = || {
            let all = HEARD.lock().unwrap().replace(vec![]).unwrap();
            let blocks = all.iter().filter(|b| b.device == one.0);
            let samples = blocks
                .flat_map(|b| b.samples.iter().enumerate().map(|(i, x)| (b.at_ns as f64 / 1e6 + i as f64 / 48.0, *x)));
            let (mut last, mut longest) = (None, 0.0f64);
            for (at, _) in samples.filter(|(_, x)| x.abs() > 0.002) {
                longest = longest.max(at - last.replace(at).unwrap_or(at));
            }
            last.map(|_| longest)
        };
        silence();
        std::thread::sleep(Duration::from_secs(1));
        println!("nothing changes: {:?}", silence().expect("nothing is recorded: isn't it allowed?"));
        let opened = || session.status().sources[0].opened;
        for what in ["another process", "and another"] {
            let before = opened();
            let _second = play(&nothing);
            until(&session, "it's opened again", |_| opened() > before);
            std::thread::sleep(Duration::from_millis(1200));
            let longest = silence().unwrap();
            println!("{what}: silent for {longest:.2} ms");
            assert!(longest < 3.0);
        }
        std::thread::sleep(Duration::from_millis(1200));
        println!("that one ended: {:?}", silence());
        drop(first);
        *HEARD.lock().unwrap() = None;
        drop(session);
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// An insert's devices run beside the others, and don't set the clock.
    #[test]
    #[ignore = "opens the Mac's default output (silently)"]
    fn inserts_go_to_devices() {
        let _one = Fake::plug_in("busmix-test-5");
        let _two = Fake::plug_in("busmix-test-6");
        // nothing is heard: it goes out silent
        let mut config = setup(&[TONE], &[""]);
        config.inputs[0].detour.send = -60.0;
        let session = Session::start(&config, None).unwrap();
        let input = Strip::Input(0);
        let to = |device: &str| DetourPlace { output: Some(device.into()), ..Default::default() };
        session.set_detour(input, to("busmix-test-5")).unwrap();
        until(&session, "it goes out", |s| running(&s.status().sends[0]));
        assert_eq!(session.status().master, None, "it's nobody's main output");
        let frames = session.status().sends[0].frames;
        std::thread::sleep(Duration::from_secs(2));
        let now = session.status().sends[0].clone();
        assert_eq!((now.opened, now.glitches), (1, 0));
        assert!(now.frames > frames + 48_000);
        assert!(near(peak(&session, 0), LEVEL), "nothing should come back, so it plays its own sound");

        // a bus sets the clock, on another device or the same
        let bus = |device: &str| Bus { device: Some(device.into()), mute: true, ..Bus::new(new_id(), device.into()) };
        for device in ["busmix-test-6", "busmix-test-5"] {
            let bus = session.add_bus(&bus(device)).unwrap();
            until(&session, "the bus is the clock", |s| s.status().master == Some(bus));
            until(&session, "both run", |s| running(&s.status().sends[0]) && running(&s.status().buses[bus]));
            session.remove_bus(bus);
            until(&session, "there's no clock", |s| s.status().master.is_none());
            until(&session, "it still goes out", |s| running(&s.status().sends[0]));
        }

        // what should come back, but can't
        session.set_detour(input, DetourPlace { input: Some("nothing".into()), ..to("busmix-test-5") }).unwrap();
        until(&session, "that's said", |s| s.status().returns[0].problem.as_deref() == Some("not connected"));
        assert!(near(peak(&session, 0), LEVEL));
        session.controls().inputs[0].detour.silent.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(peak(&session, 0), 0.0);
        session.set_detour(input, DetourPlace::default()).unwrap();
        until(&session, "it ends", |s| s.status().sends[0].unused);
        assert!(near(peak(&session, 0), LEVEL));
    }

    /// Buses on the same device, which is opened once.
    #[test]
    #[ignore = "opens the Mac's default output (silently)"]
    fn buses_share_a_device() {
        let _one = Fake::plug_in("busmix-test-4");
        let bus = |more: &str| format!("device = \"busmix-test-4\"\nmute = true\n{more}");
        let config = setup(&[TONE], &[&bus("outputs = [1]"), &bus("outputs = [2]"), &bus("")]);
        let session = Session::start(&config, None).unwrap();
        let all = |s: &Session| (0..3).all(|b| running(&s.status().buses[b]));
        let leads = |s: &Session| s.status().master == Some(0) && s.status().buses[0].delay_ms == 0.0;
        until(&session, "all run", |s| all(s) && leads(s));
        let status = session.status();
        assert_eq!(
            status.buses[..3].iter().map(|b| b.using.clone()).collect::<Vec<_>>(),
            [vec![1], vec![2], vec![1, 2]]
        );
        assert!(status.buses[..3].iter().all(|b| b.frames.abs_diff(status.buses[0].frames) == 0 && b.delay_ms == 0.0));
        // without the first one, the others go on undisturbed
        session.remove_bus(0);
        until(&session, "the clock is another's", |s| s.status().master == Some(1));
        session.set_bus_outputs(1, &[2, 1]).unwrap();
        until(&session, "sides are swapped", |s| s.status().buses[1].using == [2, 1]);
        let after = session.status();
        assert_eq!((after.buses[1].opened, after.buses[1].glitches, after.buses[2].opened), (1, 0, 1));
        assert!(after.buses[1].frames > status.buses[1].frames);

        let c = session.controls().clone();
        let cross = |at, on| session.layout().set_output_cell(&c, 2, &[1, 2], at, Cell { on, db: 0.0 });
        cross((0, 40), true);
        until(&session, "what isn't there is said", |s| {
            s.status().buses[2].problem.as_deref() == Some("the device has no output 41")
        });
        // a button goes straight to its outputs, and then the usual way does it
        session.set_bus_outputs(2, &[2, 1]).unwrap();
        until(&session, "it's as usual", |s| {
            let bus = &s.status().buses[2];
            bus.problem.is_none() && bus.using == [2, 1] && c.buses[2].outputs.get().is_none()
        });
        cross((0, 0), true);
        session.set_bus_outputs(2, &[]).unwrap();
        until(&session, "reset", |s| s.status().buses[2].using == [1, 2] && c.buses[2].outputs.get().is_none());
        assert_eq!(session.status().buses[2].opened, 1, "it ran all the time");
    }

    /// What comes in and goes out through the same device, as for playing an instrument.
    #[test]
    #[ignore = "opens the Mac's default input and output (silently)"]
    fn an_interface_has_its_inputs_at_once() {
        let _one = Fake::interface("busmix-test-7");
        let source = "{ from = { device = \"busmix-test-7\" } }";
        let mut config = setup(&[source], &["device = \"busmix-test-7\"\nmute = true"]);
        config.buffers = [("busmix-test-7".to_owned(), 64)].into();
        let session = Session::start(&config, None).unwrap();
        let status = || (session.status().sources[0].clone(), session.status().buses[0].clone());
        let both = |s: &Session| running(&s.status().sources[0]) && running(&s.status().buses[0]);
        let steady = |what: &str| {
            until(&session, what, both);
            std::thread::sleep(Duration::from_millis(500));
            let before = status();
            std::thread::sleep(Duration::from_secs(2));
            let after = status();
            println!("{what}: {:.1} ms, in {} and out {} frames", after.0.delay_ms, after.0.frames, after.1.frames);
            assert_eq!((after.0.glitches, after.1.glitches), (before.0.glitches, before.1.glitches));
            // what is said about them can be half a second old
            assert!(after.0.frames - before.0.frames > 60_000, "{before:?} {after:?}");
            after
        };
        let (input, output) = steady("together");
        assert_eq!((input.delay_ms, input.block, output.opened), (0.0, 64, 1));
        assert!(!input.silent, "nothing arrives, not even noise");
        // another size opens both again
        session.set_buffer("busmix-test-7", Some(256)).unwrap();
        until(&session, "larger", |s| both(s) && s.status().sources[0].block == 256);
        assert_eq!(steady("256 samples").0.delay_ms, 0.0);
        // the input leaves and returns, and the output doesn't stop for it
        let opened = status().1.opened;
        let source = session.config().inputs[0].sources[0].clone();
        session.remove_source(0);
        std::thread::sleep(Duration::from_millis(500));
        assert!(running(&status().1));
        assert_eq!(session.add_source(0, &source).unwrap(), 0);
        assert_eq!(steady("back").1.opened, opened);
        // at another rate, it has to be resampled
        session.set_sound(Sound { rate: 96_000, ..Sound::default() }).unwrap();
        assert!(steady("resampled").0.delay_ms > 1.0);
        session.set_sound(Sound::default()).unwrap();
        assert_eq!(steady("together again").0.delay_ms, 0.0);
    }

    /// The main output that's chosen, also when it was gone.
    #[test]
    #[ignore = "opens the Mac's default output (silently)"]
    fn moving_a_bus_keeps_the_main_output() {
        let _both = ["busmix-test-10", "busmix-test-11"].map(Fake::plug_in);
        let bus = |n| format!("device = \"busmix-test-{n}\"\nmute = true");
        let session = Session::start(&setup(&[TONE], &[&bus(10), "", &bus(11)]), None).unwrap();
        let both = |s: &Session| {
            let s = s.status();
            s.master == Some(0) && running(&s.buses[0]) && running(&s.buses[2])
        };
        until(&session, "the first one is it", both);
        // a virtual one changes nothing about that
        session.move_strip(Strip::Bus(1), 5);
        assert_eq!(session.config().main, None);
        session.move_strip(Strip::Bus(2), 0);
        let now = session.config();
        assert_eq!(now.buses.iter().map(|b| &*b.id).collect::<Vec<_>>(), ["b2", "b0", "b1"]);
        assert_eq!(now.main.as_deref(), Some("b0"), "also from the next start on");
        std::thread::sleep(Duration::from_millis(500));
        assert!(both(&session));
        assert_eq!(session.status().buses.iter().map(|b| b.opened).sum::<u64>(), 2, "nothing was opened again");
    }

    #[test]
    #[ignore = "opens the Mac's default output (silently)"]
    fn the_main_output_can_be_chosen() {
        let _one = Fake::plug_in("busmix-test-8");
        let two = Fake::plug_in("busmix-test-9");
        let bus = |n| format!("device = \"busmix-test-{n}\"\nmute = true");
        let mut config = setup(&[TONE], &[&bus(8), &bus(9)]);
        config.main = Some("b1".into());
        let session = Session::start(&config, None).unwrap();
        let main = |b: usize| {
            move |s: &Session| {
                let s = s.status();
                s.master == Some(b) && s.buses[b].delay_ms == 0.0 && running(&s.buses[0]) && running(&s.buses[1])
            }
        };
        until(&session, "the chosen one is it from the start", main(1));
        assert_eq!(session.status().buses.iter().map(|b| b.opened).sum::<u64>(), 2, "each was opened once");
        session.set_main(Some(0)).unwrap();
        until(&session, "the other one", main(0));
        session.set_main(Some(1)).unwrap();
        until(&session, "and back", main(1));
        assert_eq!(session.config().main.as_deref(), Some("b1"));

        drop(two);
        until(&session, "the first one takes over", |s| {
            let s = s.status();
            s.master == Some(0) && running(&s.buses[0]) && s.buses[1].problem.is_some()
        });
        let _two = Fake::plug_in("busmix-test-9");
        until(&session, "the chosen one returns", main(1));
        // then it stays that way
        let opened = |s: &Session| [0, 1].map(|b| s.status().buses[b].opened);
        let before = opened(&session);
        std::thread::sleep(Duration::from_secs(3));
        assert!(main(1)(&session));
        assert_eq!(opened(&session), before);

        session.set_main(None).unwrap();
        until(&session, "the first one without a choice", main(0));
        session.set_main(Some(1)).unwrap();
        until(&session, "chosen again", main(1));
        session.remove_bus(1);
        until(&session, "it's removed", |s| s.status().master == Some(0) && running(&s.status().buses[0]));
        assert_eq!((session.layout().main, session.config().main), (None, None));
        assert!(session.set_main(Some(1)).is_err());
    }

    /// Each device with its own size, and what it takes to change one.
    #[test]
    #[ignore = "opens the Mac's default output (silently)"]
    fn devices_have_their_own_buffers() {
        let (_one, _two) = (Fake::plug_in("busmix-test-5"), Fake::plug_in("busmix-test-6"));
        let bus = |n| format!("device = \"busmix-test-{n}\"\nmute = true");
        let mut config = setup(&[TONE], &[&bus(5), &bus(6)]);
        config.buffers = [("busmix-test-5".to_owned(), 64)].into();
        let session = Session::start(&config, None).unwrap();
        let runs = |blocks: [u32; 2]| {
            move |s: &Session| (0..2).all(|b| running(&s.status().buses[b]) && s.status().buses[b].block == blocks[b])
        };
        let opened = || [0, 1].map(|b| session.status().buses[b].opened);
        let delay = |what| {
            std::thread::sleep(Duration::from_secs(3));
            let bus = &session.status().buses[1];
            println!("{what}: {:.1} ms later, {} glitches", bus.delay_ms, bus.glitches);
            bus.delay_ms
        };
        let first = |s: &Session| s.status().master == Some(0);
        until(&session, "both have their size", |s| runs([64, 480])(s) && first(s));
        assert_eq!(session.status().buses[1].device.as_deref(), Some("busmix-test-6"));
        let mixed = delay("64 and 480");
        // the one that follows, alone
        let before = opened();
        session.set_buffer("busmix-test-6", Some(96)).unwrap();
        until(&session, "the second is smaller", runs([64, 96]));
        assert_eq!(opened(), [before[0], before[1] + 1]);
        let small = delay("64 and 96");
        assert!(small < mixed - 5.0, "{small} instead of {mixed}");
        // that of all others is nobody's now
        session.set_sound(Sound { buffer: 1024, ..Sound::default() }).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(runs([64, 96])(&session));
        assert_eq!(opened(), [before[0], before[1] + 1]);
        // the clock, and back: the other mustn't keep the delay of large blocks
        session.set_buffer("busmix-test-5", None).unwrap();
        until(&session, "the first is as usual", runs([1024, 96]));
        assert!(delay("1024 and 96") > small + 10.0);
        session.set_buffer("busmix-test-5", Some(64)).unwrap();
        until(&session, "the first is small again", runs([64, 96]));
        assert!((delay("64 and 96 again") - small).abs() < 1.5);
        assert_eq!(session.status().master, Some(0));
        assert!(session.set_buffer("busmix-test-5", Some(5)).is_err());
        assert_eq!(session.config().buffers.len(), 2);
    }

    /// How each size does with the real default output, and one that follows it.
    #[test]
    #[ignore = "opens the Mac's default output (silently), for half a minute"]
    fn every_buffer_and_rate_runs() {
        let _one = Fake::plug_in("busmix-test-3");
        let device = |d| format!("device = \"{d}\"\nmute = true");
        let config = setup(&[TONE], &[&device("default"), &device("busmix-test-3")]);
        let session = Session::start(&config, None).unwrap();
        for rate in Sound::RATES {
            for buffer in Sound::BUFFERS {
                let sound = Sound { rate, buffer };
                session.set_sound(sound).unwrap();
                let started = Instant::now();
                let right = |s: &SlotStatus| running(s) && s.block == sound.frames_at(s.rate);
                until(&session, "both run with it", |s| s.status().buses[..2].iter().all(right));
                let took = started.elapsed().as_millis();
                std::thread::sleep(Duration::from_millis(500));
                let before = session.status();
                std::thread::sleep(Duration::from_millis(1500));
                let after = session.status();
                let glitches =
                    |s: &busmix_io::Status| s.sources[0].glitches + s.buses[0].glitches + s.buses[1].glitches;
                println!(
                    "{rate} Hz, {buffer}: {} frames at {} Hz, ready in {took} ms, second output {:.1} ms later, {} glitches",
                    after.buses[0].block,
                    after.buses[0].rate,
                    after.buses[1].delay_ms,
                    glitches(&after) - glitches(&before)
                );
            }
        }
    }
}

/// The samples of a WAV file with floating point ones
fn samples(path: &std::path::Path) -> Vec<f32> {
    let file = std::fs::read(path).unwrap();
    let data = file.windows(4).position(|w| w == b"data").unwrap() + 8;
    file[data..].as_chunks().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

#[test]
fn a_recorder_writes_what_a_bus_plays() {
    let folder = std::env::temp_dir().join(format!("busmix-records-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut config = setup(&[TONE], &["recorder = { format = \"wav\", quality = 32 }", ""]);
    config.buses[0].recorder.as_mut().unwrap().folder = Some(folder.clone());
    let session = Session::start(&config, None).unwrap();
    assert_eq!(session.config().buses[0].recorder, config.buses[0].recorder);
    until(&session, "the tone arrives", |s| near(peak(s, 0), LEVEL));
    assert_eq!(session.recorder(0), Default::default());
    assert!(session.record(1, true).is_err() && session.record(7, true).is_err());

    let long = |s: &Session| s.recorder(0).length > Duration::from_millis(400);
    session.record(0, true).unwrap();
    until(&session, "it records", long);
    let other = Recorder::default();
    assert!(session.recorder(0).recording && session.set_recorder(0, other.clone()).is_err());
    session.record(0, false).unwrap();
    assert!(!session.recorder(0).recording);
    session.end_recordings();
    let first = session.recorder(0);
    let sound = samples(first.file.as_ref().unwrap());
    assert_eq!(first.length, Duration::from_secs_f64(sound.len() as f64 / 96_000.0));
    assert_eq!((first.problem, first.missed), (None, Duration::ZERO));
    // once it has begun, a sine without a gap: each sample follows from the two before
    let begins = sound.iter().position(|s| *s != 0.0).unwrap() / 2 + 300;
    let left: Vec<_> = sound.iter().step_by(2).skip(begins).collect();
    let turn = 2.0 * (std::f32::consts::TAU * 440.0 / 48_000.0).cos();
    assert!(left.len() > 10_000 && left.windows(3).all(|s| (turn * s[1] - s[0] - s[2]).abs() < 1e-5));
    assert!(near(left.iter().fold(0.0, |m, s| s.abs().max(m)), LEVEL));

    // everything that a file can't take ends it, and another one can begin
    type Change = fn(&Session);
    let changes: [(&str, Change); 3] = [
        ("channels", |s| s.set_channels(Strip::Bus(0), 6).unwrap()),
        ("rate", |s| s.set_sound(Sound { rate: 96_000, ..s.layout().sound }).unwrap()),
        ("removed", |s| s.remove_bus(0)),
    ];
    for (i, (what, change)) in changes.into_iter().enumerate() {
        session.record(0, true).unwrap();
        until(&session, what, long);
        let file = session.recorder(0).file.unwrap();
        change(&session);
        until(&session, what, |s| !s.recorder(0).recording);
        session.end_recordings();
        let level = samples(&file).iter().fold(0.0f32, |m, s| s.abs().max(m));
        assert!(near(level, LEVEL), "{what}: {level}");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), i + 2);
    }
    assert!(session.layout().bus(0).is_none() && session.record(0, true).is_err());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_mono_bus_is_recorded_with_one_channel() {
    let folder = std::env::temp_dir().join(format!("busmix-mono-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut config = setup(&[TONE], &["channels = 1\nrecorder = { format = \"wav\", quality = 32 }"]);
    config.buses[0].recorder.as_mut().unwrap().folder = Some(folder.clone());
    let session = Session::start(&config, None).unwrap();
    until(&session, "the tone arrives", |s| near(peak(s, 0), LEVEL));
    session.record(0, true).unwrap();
    until(&session, "it records", |s| s.recorder(0).length > Duration::from_millis(400));
    session.record(0, false).unwrap();
    session.end_recordings();
    let done = session.recorder(0);
    let sound = samples(done.file.as_ref().unwrap());
    assert_eq!(done.length, Duration::from_secs_f64(sound.len() as f64 / 48_000.0));
    let begins = sound.iter().position(|s| *s != 0.0).unwrap() + 300;
    let turn = 2.0 * (std::f32::consts::TAU * 440.0 / 48_000.0).cos();
    assert!(sound[begins..].windows(3).all(|s| (turn * s[1] - s[0] - s[2]).abs() < 1e-5));
    assert!(near(sound.iter().fold(0.0, |m: f32, s| s.abs().max(m)), LEVEL));
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_recorder_says_why_it_cannot_start() {
    let config = setup(&[], &["recorder = { format = \"mp3\", quality = 320, folder = \"/nowhere/at/all\" }"]);
    let session = Session::start(&config, None).unwrap();
    assert!(session.record(0, true).is_err());
    let status = session.recorder(0);
    assert_eq!((status.recording, status.problem.as_deref()), (false, Some("The folder is gone")));
    // more channels than MP3 has
    session.set_channels(Strip::Bus(0), 6).unwrap();
    let recorder = session.layout().buses[0].recorder.clone().unwrap();
    assert_eq!(recorder.format(), Format { kind: FileKind::Opus, quality: 256 });
    assert!(session.set_recorder(0, Recorder { format: FileKind::Mp3, quality: 320, ..recorder.clone() }).is_err());
    let copy = session.duplicate_bus(0).unwrap();
    assert_eq!(session.layout().bus(copy).unwrap().recorder, Some(recorder));
    session.set_goes(0, Goes::Virtual { microphone: true, daw: false });
    assert_eq!(session.layout().buses[0].recorder, None);
    for bad in [
        "device = \"default\"\nrecorder = {}",
        "microphone = true\nrecorder = {}",
        "channels = 4\nrecorder = { format = \"mp3\", quality = 320 }",
        "recorder = { format = \"flac\", quality = 32 }",
    ] {
        assert!(Config::parse(&format!("[[bus]]\nid = \"b\"\nname = \"B\"\n{bad}\n")).is_err(), "{bad}");
    }
}

#[test]
fn a_bus_is_delayed_and_keeps_that() {
    let wide = "channels = 6\ndelay = { on = true, all = 20.0, channels = [0.0, 5.0, 10.0] }";
    let session = Session::start(&setup(&[TONE], &[wide]), None).unwrap();
    until(&session, "the tone arrives", |s| near(peak(s, 0), LEVEL));
    let saved = session.config();
    assert_eq!(saved.buses[0].delay.channels, [0.0, 5.0, 10.0]);
    // another rate has another engine, which needs its own
    session.set_sound(Sound { rate: 44_100, ..session.layout().sound }).unwrap();
    until(&session, "it goes on", |s| near(peak(s, 0), LEVEL));
    let copy = session.duplicate_bus(0).unwrap();
    assert_eq!(session.controls().buses[copy].lag.all.get(), 20.0);
    session.set_delayed(0, false);
    // other speakers than before have no delay
    session.set_channels(Strip::Bus(0), 2).unwrap();
    let now = session.config();
    assert_eq!((now.buses[0].delay.on, &now.buses[0].delay.channels[..]), (false, &[0.0, 5.0][..]));
    now.check().unwrap();
}

#[test]
fn loudness_is_measured_until_stopped() {
    let session = Session::start(&setup(&[TONE], &["loudness_target = -16.0"]), None).unwrap();
    let (bus, input) = (Strip::Bus(0), Strip::Input(0));
    until(&session, "the tone arrives", |s| near(peak(s, 0), LEVEL));
    assert_eq!(session.loudness(bus), Default::default());
    session.measure(bus, Measure::Start);
    until(&session, "it's measured", |s| s.loudness(bus).integrated.is_some());
    // it's -20 dB on both sides, and low notes count a bit less
    until(&session, "it's as loud", |s| s.loudness(bus).short.is_some_and(|l| (-21.5..-19.5).contains(&l)));
    assert!(session.is_measured(bus) && !session.is_measured(input));
    assert!(session.loudness(input).momentary.is_none());
    session.measure(bus, Measure::Stop);
    let stopped = session.loudness(bus);
    std::thread::sleep(Duration::from_millis(1200));
    assert!(!session.controls().buses[0].loudness.is_on(), "nobody needs it");
    assert_eq!(session.loudness(bus).integrated, stopped.integrated);
    session.measure(bus, Measure::GoOn);
    until(&session, "it goes on", |s| s.loudness(bus).seconds > stopped.seconds + 0.3);
    session.measure(bus, Measure::Start);
    assert!(session.loudness(bus).seconds < stopped.seconds);
    // who only looks gets what's now
    session.watch_loudness(input);
    until(&session, "it's seen", |s| s.loudness(input).momentary.is_some());
    assert!(session.loudness(input).seconds == 0.0 && !session.loudness_course(input).is_empty());
    until(&session, "it rests", |s| !s.controls().inputs[0].loudness.is_on());
    assert_eq!(session.config().buses[0].loudness_target, Some(-16.0));
    // what's next in its place has nothing of it
    session.remove_bus(0);
    let next = session.add_bus(&Bus::new("next".into(), "Next".into())).unwrap();
    assert_eq!((next, session.loudness(bus)), (0, Default::default()));
    session.measure(Strip::Bus(5), Measure::Start);
    assert!(!session.is_measured(Strip::Bus(5)), "it isn't there");
}

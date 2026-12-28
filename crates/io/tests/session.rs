//! Sessions with devices that come and go. Everything played is silent.

use busmix_io::engine::{Cell, Grid, Matrix};
use busmix_io::{Bus, Config, Crossing, From, Goes, Input, Session, SlotStatus, Sound, Source, Strip, new_id};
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
        let sound = Sound { rate: Sound::RATES[n % 3], buffer: Sound::BUFFERS[n % 4] };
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
    for bad in [0, 1, 3, 10] {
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
    let input = &mut config.inputs[1];
    (input.gate.on, input.gate.threshold) = (true, -52.3);
    (input.equalizer.cutting, input.equalizer.cut, input.equalizer.high_gain) = (true, 120.0, -2.5);
    (input.compressor.on, input.compressor.ratio, input.compressor.makeup) = (true, 4.5, 3.1);
    let session = Session::start(&config, None).unwrap();
    assert_eq!(session.config(), config);
    let copy = session.duplicate_input(1).unwrap();
    assert_eq!(session.config().inputs[2].compressor, config.inputs[1].compressor);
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
    use busmix_io::platform;
    use objc2_core_audio::*;
    use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFString, CFType};
    use std::ptr::NonNull;

    /// A device that can be unplugged: an aggregate of the default output, which only this program sees.
    struct Fake(AudioObjectID);
    impl Fake {
        fn plug_in(uid: &str) -> Self {
            let real = platform::devices().unwrap().into_iter().find(|d| d.default_output).expect("no output device");
            let text = |s: &str| CFString::from_str(s);
            let dictionary = |items: &[(&std::ffi::CStr, &CFType)]| {
                let keys: Vec<_> = items.iter().map(|(k, _)| text(k.to_str().unwrap())).collect();
                let keys: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
                let values: Vec<&CFType> = items.iter().map(|(_, v)| *v).collect();
                CFDictionary::from_slices(&keys, &values)
            };
            let (uid, real) = (text(uid), text(&real.id));
            let part = dictionary(&[(kAudioSubDeviceUIDKey, &real)]);
            let parts = CFArray::from_objects(&[&*part]);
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
        until(&session, "both outputs run", both);
        assert_eq!(session.status().master, Some(0));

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

    /// Buses on the same device, which is opened once.
    #[test]
    #[ignore = "opens the Mac's default output (silently)"]
    fn buses_share_a_device() {
        let _one = Fake::plug_in("busmix-test-4");
        let bus = |more: &str| format!("device = \"busmix-test-4\"\nmute = true\n{more}");
        let config = setup(&[TONE], &[&bus("outputs = [1]"), &bus("outputs = [2]"), &bus("")]);
        let session = Session::start(&config, None).unwrap();
        let all = |s: &Session| (0..3).all(|b| running(&s.status().buses[b]));
        until(&session, "all run", all);
        let status = session.status();
        assert_eq!(status.master, Some(0));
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

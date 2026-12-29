//! Real virtual devices, seen from an application. These replace the ones there are, so no mixer may run, and the next
//! one brings its own back. Nothing is audible.

use busmix_io::{Bus, Config, Device, From, Goes, Input, Session, Sound, Source, Strip, files, platform};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HZ: f32 = 997.0;

fn until<T>(what: &str, seconds: u64, mut ready: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(done) = ready() {
            println!("{what}: after {} ms", started.elapsed().as_millis());
            return done;
        }
        assert!(started.elapsed() < Duration::from_secs(seconds), "{what}: {:#?}", ours());
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn ours() -> Vec<Device> {
    platform::devices().unwrap().into_iter().filter(|d| d.own).collect()
}
/// Windows adds more in brackets.
fn named(name: &str) -> Option<Device> {
    ours().into_iter().find(|d| d.name == name || d.name.starts_with(&format!("{name} (")))
}

/// Records like an application would.
struct App {
    stream: busmix_io::Stream,
    wrong: Arc<AtomicU64>,
}
impl App {
    fn new(device: &str) -> Self {
        let wrong = Arc::new(AtomicU64::new(0));
        let count = wrong.clone();
        let stream = platform::open_input(device, Sound::default(), |shape| {
            let (rate, pairs) = (shape.rate, shape.pairs());
            // each sample of a tone follows from the two before
            let k = 2.0 * (HZ as f64 / rate as f64 * std::f64::consts::TAU).cos();
            let (mut a, mut b, mut n) = (0f64, 0f64, 0u64);
            Box::new(move |frames, _| {
                for [x, _] in frames.iter().step_by(pairs) {
                    let x = *x as f64;
                    n += 1;
                    if n > rate as u64 && (x - k * a + b).abs() > 1e-3 || n > rate as u64 && a == 0.0 && b == 0.0 {
                        count.fetch_add(1, Relaxed);
                    }
                    (b, a) = (a, x);
                }
            })
        });
        Self { stream: stream.unwrap(), wrong }
    }
    /// Wrong samples so far, and why the stream ended if it did.
    fn state(&mut self) -> (u64, Option<String>) {
        (self.wrong.load(Relaxed), self.stream.failure())
    }
}

#[test]
#[ignore = "replaces the virtual devices of this computer"]
fn devices_follow_the_setup_while_in_use() {
    let microphone = |id: &str, name: &str| Bus { microphone: true, ..Bus::new(id.into(), name.into()) };
    let input = Input {
        to: vec!["test-mic".into()],
        sources: vec![Source::new(From::Tone(HZ))],
        ..Input::new("test-out".into(), "Test Out".into())
    };
    let config = Config { inputs: vec![input], buses: vec![microphone("test-mic", "Test Mic")], ..Default::default() };
    let session = Session::start(&config, Some(files::only_one().unwrap())).unwrap();
    let first = until("the microphone appears", 15, || named("Test Mic").filter(|d| d.inputs == 2));
    let mut app = App::new(&first.id);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(app.state(), (0, None), "before anything changes");

    for name in ["Team calls", "Giochi \u{e8} \u{1f3ae}", "Test Mic"] {
        session.rename_bus(0, name).unwrap();
        let now = until(&format!("renamed to {name}"), 15, || named(name));
        std::thread::sleep(Duration::from_millis(1500));
        println!("  same device: {}, the application: {:?}", now.id == first.id, app.state());
        assert_eq!(ours().len(), 1, "{:#?}", ours());
        assert_eq!(now.id, first.id, "applications would lose it");
        assert_eq!(app.state(), (0, None), "the application noticed");
    }

    // others come and go
    let second = session.add_bus(&microphone("test-mic-2", "Second")).unwrap();
    until("a second one appears", 15, || named("Second"));
    let output = session.add_source(0, &Source::new(From::Output)).unwrap();
    until("the input is an output too", 15, || named("Test Out").filter(|d| d.outputs == 2));
    session.set_goes(second, Goes::Virtual { microphone: false, daw: false });
    until("the second one goes", 15, || named("Second").is_none().then_some(()));
    session.remove_source(output);
    until("the output goes", 15, || named("Test Out").is_none().then_some(()));
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(app.state(), (0, None), "others disturbed it");
    session.remove_bus(0);
    until("all are gone", 15, || ours().is_empty().then_some(()));
}

#[test]
#[ignore = "replaces the virtual devices of this computer"]
fn devices_follow_the_sample_rate() {
    let text = format!(
        "[[input]]\nid = \"test-out\"\nname = \"Test Out\"\nto = [\"test-mic\"]\n\
         source = [{{ from = {{ tone = {HZ:.1} }} }}, {{ from = \"output\" }}]\n\
         [[bus]]\nid = \"test-mic\"\nname = \"Test Mic\"\nmicrophone = true\n"
    );
    let session = Session::start(&Config::parse(&text).unwrap(), Some(files::only_one().unwrap())).unwrap();
    let first = until("the microphone appears", 15, || named("Test Mic").filter(|d| d.inputs == 2));
    for rate in [48_000, 96_000, 44_100, 48_000] {
        session.set_sound(Sound { rate, buffer: 256 }).unwrap();
        let both = || named("Test Mic").filter(|d| d.rate == rate && named("Test Out").is_some_and(|d| d.rate == rate));
        let now = until(&format!("{rate} Hz"), 15, || {
            let problem = session.status().cables;
            assert_eq!(problem, None);
            both()
        });
        assert_eq!(now.id, first.id, "applications would lose it");
        assert_eq!(session.status().cables, None);
        let mut app = App::new(&first.id);
        std::thread::sleep(Duration::from_secs(4));
        assert_eq!(app.stream.shape.rate, rate);
        assert!(app.stream.activity.heard.load(Relaxed), "only silence");
        assert_eq!(app.state(), (0, None), "at {rate} Hz");
    }
}

/// A tone of its own for each channel, so that none can be another's.
fn hz(channel: usize) -> f64 {
    431.0 + 170.0 * channel as f64
}

/// Plays them to all channels of a device, like an application would.
fn play(device: &str) -> busmix_io::Stream {
    let make = |shape: busmix_io::Shape| -> busmix_io::OutputFn {
        let (mut n, pairs) = (0u64, shape.pairs());
        let step = move |channel: usize| hz(channel) / shape.rate as f64;
        Box::new(move |frames, _| {
            for frame in frames.chunks_exact_mut(pairs) {
                for (i, x) in frame.iter_mut().flatten().enumerate() {
                    *x = ((n as f64 * step(i)).fract() * std::f64::consts::TAU).sin() as f32 * 0.25;
                }
                n += 1;
            }
        })
    };
    platform::open_output(device, Sound::default(), make).unwrap()
}

#[test]
#[ignore = "replaces the virtual devices of this computer"]
fn every_channel_of_wide_devices_arrives() {
    let text = "[[input]]\nid = \"test-out\"\nname = \"Test Out\"\nchannels = 8\nto = [\"test-mic\"]\n\
         source = [{ from = \"output\" }]\n\
         [[bus]]\nid = \"test-mic\"\nname = \"Test Mic\"\nmicrophone = true\nchannels = 8\n";
    let session = Session::start(&Config::parse(text).unwrap(), Some(files::only_one().unwrap())).unwrap();
    let both = |n: usize| {
        let (out, mic) = (named("Test Out")?, named("Test Mic")?);
        ((out.outputs, mic.inputs) == (n as u32, n as u32)).then_some((out, mic))
    };
    let first = until("8 channels", 20, || both(8));
    for n in [8, 6, 4, 2, 8] {
        let layout = session.layout();
        for strip in [Strip::Input(layout.inputs[0].index), Strip::Bus(layout.buses[0].index)] {
            session.set_channels(strip, n).unwrap();
        }
        let (out, mic) = until(&format!("{n} channels"), 20, || both(n));
        assert_eq!((&out.id, &mic.id), (&first.0.id, &first.1.id), "applications would lose them");
        assert_eq!(session.status().cables, None);
        // what the mixer had open may just have ended with the old channels
        std::thread::sleep(Duration::from_secs(2));
        let mut player = play(&out.id);
        assert_eq!(player.shape.channels, n);
        std::thread::sleep(Duration::from_secs(1));
        let results = Arc::new(Mutex::new((0u64, vec![0u64; n], vec![0f32; n])));
        let shared = results.clone();
        let mut recorder = platform::open_input(&mic.id, Sound::default(), |shape| {
            assert_eq!(shape.channels, n);
            let ks: Vec<_> = (0..n).map(|c| 2.0 * (hz(c) / shape.rate as f64 * std::f64::consts::TAU).cos()).collect();
            let mut last = vec![[0f64; 2]; n];
            Box::new(move |frames, _| {
                let (count, wrong, loudest) = &mut *shared.lock().unwrap();
                for frame in frames.chunks_exact(shape.pairs()) {
                    *count += 1;
                    for (c, x) in frame.iter().flatten().enumerate() {
                        let [a, b] = last[c];
                        // after a second for it to settle
                        if *count > shape.rate as u64 {
                            wrong[c] += ((*x as f64 - ks[c] * a + b).abs() > 1e-3) as u64;
                            loudest[c] = loudest[c].max(x.abs());
                        }
                        last[c] = [*x as f64, a];
                    }
                }
            })
        })
        .unwrap();
        std::thread::sleep(Duration::from_secs(4));
        assert_eq!((recorder.failure(), player.failure()), (None, None));
        let (count, wrong, loudest) = &*results.lock().unwrap();
        println!("  {count} frames, wrong {wrong:?}, loudest {loudest:?}");
        assert!(*count > 100_000, "{count}");
        assert!(wrong.iter().all(|w| *w == 0), "{wrong:?}");
        assert!(loudest.iter().all(|l| (l - 0.25).abs() < 0.01), "{loudest:?}");
    }
}

/// A program that records the send and plays it back at half the level, like a DAW.
#[test]
#[ignore = "replaces the virtual devices of this computer"]
#[cfg(target_os = "macos")]
fn an_insert_goes_through_another_program() {
    use busmix_io::engine::Delay;
    let text = "[[input]]\nid = \"test\"\nname = \"Test\"\nto = [\"bus\"]\ninsert = { daw = true }\n\
         source = [{ from = { tone = 440.0 } }]\n[[bus]]\nid = \"bus\"\nname = \"Bus\"\n";
    let session = Session::start(&Config::parse(text).unwrap(), Some(files::only_one().unwrap())).unwrap();
    let peak = || {
        session.controls().buses[0].level.take_peaks();
        std::thread::sleep(Duration::from_millis(100));
        session.controls().buses[0].level.take_peaks()[0]
    };
    let level = |wanted: f32| move |now: f32| (now - wanted).abs() < 0.01;
    let ends =
        || Some((named("Test send").filter(|d| d.inputs == 2)?, named("Test return").filter(|d| d.outputs == 2)?));
    let (send, back) = until("both devices", 15, ends);
    until("its own sound", 5, || Some(peak()).filter(|p| level(0.1)(*p)));
    assert_eq!(session.status().returns[0].problem.as_deref(), Some("no program plays to it"));

    let detour = &session.controls().inputs[0].detour;
    for buffer in [480, 64] {
        session.set_sound(Sound { buffer, ..Sound::default() }).unwrap();
        let sound = Sound { buffer, ..Sound::default() };
        let (mut to, from) = busmix_io::engine::link(48_000, 48_000);
        let mut from = Some(from);
        let recorder = platform::open_input(&send.id, sound, |_| {
            Box::new(move |frames, now| to.push(frames.iter().copied(), now))
        });
        let player = platform::open_output(&back.id, sound, |_| {
            let mut from = from.take().unwrap();
            Box::new(move |out, now| {
                from.pull(out, now);
                out.iter_mut().flatten().for_each(|s| *s *= 0.5);
            })
        });
        let (mut recorder, mut player) = (recorder.unwrap(), player.unwrap());
        until("it comes back", 10, || Some(peak()).filter(|p| level(0.05)(*p)));
        std::thread::sleep(Duration::from_secs(2));
        detour.measure();
        let delay = until("the delay", 5, || match detour.delay() {
            Delay::Measuring => None,
            other => Some(other),
        });
        let Delay::Frames(frames) = delay else { panic!("{delay:?}") };
        println!("  {buffer} samples: {:.1} ms", frames as f32 / 48.0);
        assert!((64..9600).contains(&frames));
        let before = session.status();
        std::thread::sleep(Duration::from_secs(3));
        let after = session.status();
        for (b, a) in [(&before.sends[0], &after.sends[0]), (&before.returns[0], &after.returns[0])] {
            assert_eq!(b.glitches, a.glitches);
        }
        assert_eq!((recorder.failure(), player.failure()), (None, None));
        drop((recorder, player));
        until("its own sound again", 5, || Some(peak()).filter(|p| level(0.1)(*p)));
    }
    // without the insert they go
    session.set_detour(Strip::Input(0), Default::default()).unwrap();
    until("both are gone", 15, || ours().is_empty().then_some(()));
}

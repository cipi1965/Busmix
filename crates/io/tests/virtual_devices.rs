//! Real virtual devices, seen from an application. These replace the ones there are, so no mixer may run, and the next
//! one brings its own back. Nothing is audible.

use busmix_io::{Bus, Config, Device, From, Goes, Input, Session, Sound, Source, files, platform};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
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
        let stream = platform::open_input(device, Sound::default(), |rate| {
            // each sample of a tone follows from the two before
            let k = 2.0 * (HZ as f64 / rate as f64 * std::f64::consts::TAU).cos();
            let (mut a, mut b, mut n) = (0f64, 0f64, 0u64);
            Box::new(move |frames, _| {
                for [x, _] in frames {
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
    let microphone = |id: &str, name: &str| Bus {
        id: id.into(),
        number: 0,
        name: name.into(),
        device: None,
        microphone: true,
        gain: 0.0,
        mute: false,
        to: vec![],
        levels: Default::default(),
        plugins: vec![],
    };
    let input = Input {
        to: vec!["test-mic".into()],
        sources: vec![Source::new(From::Tone(HZ))],
        ..Input::new("test-out".into(), "Test Out".into())
    };
    let config =
        Config { sound: Sound::default(), inputs: vec![input], buses: vec![microphone("test-mic", "Test Mic")] };
    let session = Session::start(&config, Some(files::only_one().unwrap())).unwrap();
    let first = until("the microphone appears", 15, || named("Test Mic"));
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
    session.set_goes(second, Goes::Virtual { microphone: false });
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
    let first = until("the microphone appears", 15, || named("Test Mic"));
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
        assert_eq!(app.stream.rate, rate);
        assert!(app.stream.activity.heard.load(Relaxed), "only silence");
        assert_eq!(app.state(), (0, None), "at {rate} Hz");
    }
}

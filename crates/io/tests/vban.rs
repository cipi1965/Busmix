//! Sound that goes from one mixer to another over this computer's own network.

use busmix_io::engine::Level;
use busmix_io::{Bus, Config, From, Input, Place, Sent, Session, Source, Strip, VbanStream, new_id};
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

const HERE: Ipv4Addr = Ipv4Addr::LOCALHOST;

fn until(session: &Session, what: &str, ready: impl Fn(&Session) -> bool) {
    let started = Instant::now();
    while !ready(session) {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}: {:#?}", session.status().sources[0]);
        std::thread::sleep(Duration::from_millis(20));
    }
}
/// How loud the first two channels of a bus were in the last moment
fn peaks(session: &Session, bus: usize) -> [f32; 2] {
    let level: &Level = &session.controls().buses[bus].level;
    level.take_peaks();
    std::thread::sleep(Duration::from_millis(60));
    let peaks = level.take_peaks();
    [peaks[0], peaks[1]]
}
fn is_tone(session: &Session) -> bool {
    peaks(session, 0).iter().all(|p| (p - 0.1).abs() < 0.004)
}
fn is_silent(session: &Session) -> bool {
    peaks(session, 0) == [0.0; 2]
}

/// A mixer with an input that goes to its only bus
fn mixer(sources: Vec<Source>, sent: Sent, port: u16) -> Session {
    let bus = Bus { vban: sent, ..Bus::new(new_id(), "Bus".into()) };
    let input = Input { sources, to: vec![bus.id.clone()], ..Input::new(new_id(), "Input".into()) };
    let mut config = Config { inputs: vec![input], buses: vec![bus], ..Default::default() };
    config.vban_port.port = port;
    Session::start(&config, None).unwrap()
}
fn place(name: &str, port: u16, bits: u32) -> Place {
    Place { address: HERE, port, name: name.into(), bits }
}
fn stream(name: &str) -> Source {
    Source::new(From::Vban(VbanStream { name: name.into(), address: HERE }))
}
/// A port nobody has just now
fn free_port() -> u16 {
    UdpSocket::bind((HERE, 0)).unwrap().local_addr().unwrap().port()
}

#[test]
fn a_bus_is_heard_in_another_mixer() {
    let port = free_port();
    let receiver = mixer(vec![stream("Tone")], Sent::default(), port);
    until(&receiver, "nothing arrives yet", |s| {
        s.status().sources[0].problem.as_deref() == Some("nothing is arriving")
    });
    assert_eq!(receiver.vban_source(0).unwrap().format, None);

    let sent = Sent { on: true, places: vec![place("Tone", port, 24), place("Other", port, 16)] };
    let sender = mixer(vec![Source::new(From::Tone(440.0))], sent.clone(), free_port());
    until(&receiver, "the tone arrives", is_tone);
    assert_eq!(receiver.vban_source(0).unwrap().format.as_deref(), Some("48 kHz, 24 bit, stereo"));
    let arriving: Vec<_> = receiver.vban().arriving.into_iter().map(|(s, format)| (s.name, format)).collect();
    let format = |bits| format!("48 kHz, {bits} bit, stereo");
    assert_eq!(arriving, [("Other".into(), format(16)), ("Tone".into(), format(24))]);
    assert_eq!((receiver.vban().problem, sender.vban_problem(&sender.config().buses[0].id)), (None, None));

    // another delay takes effect while it plays, and is kept
    let opened = receiver.status().sources[0].opened;
    receiver.set_delay(0, 60).unwrap();
    assert!(receiver.set_delay(0, 1).is_err());
    assert_eq!(receiver.config().inputs[0].sources[0].delay, 60);
    until(&receiver, "the tone goes on", is_tone);
    assert_eq!(receiver.status().sources[0].opened, opened);

    // with more channels, it's opened again by itself
    sender.set_channels(Strip::Bus(0), 4).unwrap();
    until(&receiver, "four channels arrive", |s| {
        s.vban_source(0).unwrap().format.is_some_and(|f| f.ends_with("4 channels")) && is_tone(s)
    });

    // switched off, the places are kept
    sender.set_vban(0, Sent { on: false, ..sent.clone() }).unwrap();
    until(&receiver, "it ends", |s| s.status().sources[0].problem.is_some() && is_silent(s));
    assert_eq!(sender.config().buses[0].vban.places, sent.places);
    sender.set_vban(0, sent).unwrap();
    until(&receiver, "it's back", |s| s.status().sources[0].problem.is_none() && is_tone(s));
}

#[test]
fn the_port_is_shared_with_nobody() {
    let other = UdpSocket::bind((HERE, 0)).unwrap();
    let taken = other.local_addr().unwrap().port();
    let receiver = mixer(vec![stream("Tone"), stream("Tone")], Sent::default(), taken);
    let problem = format!("port {taken} is taken");
    until(&receiver, "the port is taken", |s| s.status().sources[0].problem.as_ref() == Some(&problem));
    assert_eq!(receiver.vban().problem, Some(problem));

    // twice the same stream: each is a source of its own
    let port = free_port();
    receiver.set_vban_port(port).unwrap();
    assert!(receiver.set_vban_port(80).is_err());
    let sent = Sent { on: true, places: vec![place("Tone", port, 16)] };
    let sender = mixer(vec![Source::new(From::Tone(440.0))], sent, free_port());
    until(&receiver, "both arrive", |s| s.status().sources[..2].iter().all(|x| x.problem.is_none() && x.frames > 0));
    receiver.controls().sources[1].mute.store(true, Relaxed);
    until(&receiver, "one is heard", is_tone);
    drop(other);

    // a copy of a bus isn't sent, as two streams with one name would be taken for one
    let copy = sender.duplicate_bus(0).unwrap();
    assert_eq!(sender.layout().bus(copy).unwrap().vban, Sent::default());
    assert!(sender.set_vban(0, Sent { on: true, places: vec![place("Tone", port, 16); 9] }).is_err());
}

#[test]
fn it_listens_only_when_that_is_of_use() {
    let port = free_port();
    let session = mixer(vec![], Sent::default(), port);
    let is_free = || UdpSocket::bind((HERE, port)).is_ok();
    std::thread::sleep(Duration::from_millis(600));
    assert!(is_free());
    session.watch_vban(true);
    until(&session, "it listens", |_| !is_free());
    session.watch_vban(false);
    until(&session, "it stops", |_| is_free());
}

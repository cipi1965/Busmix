//! A MIDI controller that only seems to be there, on the Mac. Other programs see it for a moment too.
#![cfg(target_os = "macos")]

use busmix_io::{Config, Control, Does, Midi, Session, Signal};
use objc2_core_foundation::CFString;
use std::ffi::c_void;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Read = unsafe extern "C" fn(*const u8, *mut c_void, *mut c_void);

#[link(name = "CoreMIDI", kind = "framework")]
unsafe extern "C" {
    fn MIDIClientCreate(name: &CFString, notify: *const c_void, context: *const c_void, client: *mut u32) -> i32;
    fn MIDIClientDispose(client: u32) -> i32;
    fn MIDISourceCreate(client: u32, name: &CFString, source: *mut u32) -> i32;
    fn MIDIDestinationCreate(client: u32, name: &CFString, read: Read, context: *mut c_void, end: *mut u32) -> i32;
    fn MIDIReceived(source: u32, packets: *const u8) -> i32;
}

static TOLD: Mutex<Vec<[u8; 3]>> = Mutex::new(vec![]);

unsafe extern "C" fn told(list: *const u8, _: *mut c_void, _: *mut c_void) {
    // SAFETY: a list with a packet: a count, a time, a length and the message
    let message = unsafe { list.add(14).cast::<[u8; 3]>().read_unaligned() };
    TOLD.lock().unwrap().push(message);
}

fn until(what: &str, is: impl Fn() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < Duration::from_secs(5), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// `cargo test -p busmix-io --test midi -- --ignored`
#[test]
#[ignore = "needs the system's MIDI server"]
fn a_device_is_learned_used_and_told() {
    let name = format!("Busmix test {}", std::process::id());
    let (mut client, mut source, mut end) = (0, 0, 0);
    // SAFETY: each only writes a number, and the texts are kept by the system
    unsafe {
        let text = CFString::from_str(&name);
        assert_eq!(MIDIClientCreate(&text, std::ptr::null(), std::ptr::null(), &mut client), 0);
        assert_eq!(MIDISourceCreate(client, &text, &mut source), 0);
        assert_eq!(MIDIDestinationCreate(client, &text, told, std::ptr::null_mut(), &mut end), 0);
    }
    let send = |message: [u8; 3]| {
        let mut list = [0u8; 20];
        (list[0], list[12]) = (1, 3);
        list[14..17].copy_from_slice(&message);
        // SAFETY: a whole list with one packet
        unsafe { MIDIReceived(source, list.as_ptr()) };
    };
    let setup = r#"input = [{ id = "mic", name = "Microphone" }]"#;
    let s = Arc::new(Session::start(&Config::parse(setup).unwrap(), None).unwrap());
    s.start_midi();
    until("it's found", || s.midi_devices().iter().any(|d| d.name == name && d.listens));

    s.learn_midi(true);
    send([0x90, 36, 100]);
    let learned = Mutex::new(None);
    until("it's learned", || {
        *learned.lock().unwrap() = s.learned_midi();
        learned.lock().unwrap().is_some()
    });
    let pad = learned.into_inner().unwrap().unwrap();
    assert_eq!(pad, Midi { device: name.clone(), channel: 1, signal: Signal::Note(36) });
    let fader = Midi { signal: Signal::Control(7), ..pad.clone() };
    let control = |does: fn(String) -> Does, midi| Control { does: does("mic".into()), key: None, midi: Some(midi) };
    s.set_controls(vec![control(Does::Mute, pad), control(Does::Level, fader)]);
    s.set_sends_back(&name, true);

    let level = &s.controls().inputs[0].level;
    send([0x80, 36, 0]);
    send([0x90, 36, 100]);
    until("muted", || level.mute.load(Relaxed));
    let light = |on: u8| TOLD.lock().unwrap().iter().rfind(|m| m[0] == 0x90) == Some(&[0x90, 36, on]);
    until("its light is on", || light(127));
    send([0x90, 36, 0]);
    send([0x90, 36, 100]);
    until("not muted", || !level.mute.load(Relaxed));
    until("its light is off", || light(0));

    // 0 dB is far from the bottom: nothing jumps until the knob has passed it
    send([0xb0, 7, 10]);
    send([0xb0, 7, 20]);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(level.db(), 0.0);
    send([0xb0, 7, 127]);
    until("the knob has it", || level.db() > 11.9);
    send([0xb0, 7, 20]);
    until("it follows", || level.db() < -20.0);
    // moved elsewhere, the fader of the device comes along
    level.set_db(0.0);
    until("it's told", || {
        TOLD.lock().unwrap().iter().rfind(|m| m[0] == 0xb0).is_some_and(|m| (90..110).contains(&m[2]))
    });
    s.stop_midi();
    // SAFETY: nothing uses it any more
    unsafe { MIDIClientDispose(client) };
}

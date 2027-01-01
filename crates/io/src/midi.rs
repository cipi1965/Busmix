//! MIDI devices: what's pressed and moved on them, and what they're told.

use crate::Result;
use crate::control::Hands;
use crate::session::{Session, lock};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
#[path = "midi_mac.rs"]
mod ports;
#[cfg(windows)]
#[path = "windows/midi.rs"]
mod ports;

use ports::Ports;

pub(crate) type Message = [u8; 3];

/// How long all devices are listened to after the last look
const WATCHED: Duration = Duration::from_secs(2);
const LOOK: Duration = Duration::from_secs(1);
const TELL: Duration = Duration::from_millis(40);

/// Something on a device, numbered as MIDI does: notes, controls and programs from 0
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Signal {
    Note(u8),
    Control(u8),
    Program(u8),
    /// What some devices use for faders, as it has finer steps
    PitchBend,
}

impl Signal {
    pub(crate) fn most(self) -> u16 {
        if self == Signal::PitchBend { 16_383 } else { 127 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Midi {
    /// Its name
    pub device: String,
    /// 1 to 16
    pub channel: u8,
    pub signal: Signal,
}

impl Midi {
    pub(crate) fn check(&self) -> Result<()> {
        let number = match self.signal {
            Signal::Note(n) | Signal::Control(n) | Signal::Program(n) => n,
            Signal::PitchBend => 0,
        };
        let fits = (1..=16).contains(&self.channel) && number <= 127;
        if fits { Ok(()) } else { Err("MIDI has the channels 1 to 16 and the numbers 0 to 127".into()) }
    }
    /// For people
    pub fn text(&self) -> String {
        const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
        let what = match self.signal {
            Signal::Note(n) => format!("Note {}{}", NAMES[usize::from(n % 12)], i32::from(n / 12) - 1),
            Signal::Control(n) => format!("Control {n}"),
            // counted from 1, as most devices do
            Signal::Program(n) => format!("Program {}", u16::from(n) + 1),
            Signal::PitchBend => "Pitch bend".into(),
        };
        format!("{what}, channel {}", self.channel)
    }
    /// None for a program, which isn't a state
    pub(crate) fn message(&self, value: u16) -> Option<Message> {
        let channel = self.channel - 1;
        let low = (value & 127) as u8;
        match self.signal {
            Signal::Note(n) => Some([0x90 | channel, n, low]),
            Signal::Control(n) => Some([0xb0 | channel, n, low]),
            Signal::PitchBend => Some([0xe0 | channel, low, (value >> 7) as u8 & 127]),
            Signal::Program(_) => None,
        }
    }
}

/// Something was pressed, let go or moved.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Heard {
    pub midi: Midi,
    /// Up to [`Signal::most`]
    pub value: u16,
}

impl Heard {
    fn of(device: &str, [status, a, b]: Message) -> Option<Self> {
        let (signal, value) = match status & 0xf0 {
            0x80 => (Signal::Note(a), 0),
            0x90 => (Signal::Note(a), b.into()),
            0xb0 => (Signal::Control(a), b.into()),
            0xc0 => (Signal::Program(a), 127),
            0xe0 => (Signal::PitchBend, u16::from(b) << 7 | u16::from(a)),
            _ => return None,
        };
        Some(Self { midi: Midi { device: device.into(), channel: (status & 15) + 1, signal }, value })
    }
}

/// The messages in a stream of bytes. Those of a maker's own and those without a channel are left out.
#[cfg_attr(windows, allow(dead_code))]
fn messages(bytes: &[u8], mut each: impl FnMut(Message)) {
    let (mut status, mut first) = (0, None);
    for byte in bytes.iter().copied() {
        match byte {
            // those about time can be in the middle of others
            0xf8.. => {}
            0xf0.. => (status, first) = (0, None),
            0x80.. => (status, first) = (byte, None),
            _ if status == 0 => {}
            _ => match first.take() {
                _ if matches!(status & 0xf0, 0xc0 | 0xd0) => each([status, byte, 0]),
                Some(a) => each([status, a, byte]),
                None => first = Some(byte),
            },
        }
    }
}

/// A device that's connected
#[derive(Clone, Debug, PartialEq)]
pub struct MidiDevice {
    pub name: String,
    /// Whether it can be told what changes
    pub listens: bool,
}

#[derive(Default)]
struct State {
    devices: Vec<MidiDevice>,
    watched: Option<Instant>,
    learning: bool,
    learned: Option<Midi>,
}

pub(crate) struct Devices {
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Default for Devices {
    fn default() -> Self {
        Self { state: Arc::default(), stop: Arc::default(), thread: Mutex::new(None) }
    }
}

impl Devices {
    /// The thread ends with this, and doesn't keep the session.
    pub fn start(&self, session: Weak<Session>) {
        let (state, stop) = (self.state.clone(), self.stop.clone());
        let run = move || run(&session, &state, &stop);
        *lock(&self.thread) = std::thread::Builder::new().name("MIDI".into()).spawn(run).ok();
    }
}
impl Devices {
    fn stop(&self) {
        self.stop.store(true, SeqCst);
        let Some(thread) = lock(&self.thread).take() else { return };
        // it can be the last one to have the session
        if thread.thread().id() != std::thread::current().id() {
            let _ = thread.join();
        }
    }
}
impl Drop for Devices {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Session {
    /// Keys and MIDI devices work from now on. They don't for a session that runs beside another one.
    pub fn start_midi(self: &Arc<Self>) {
        self.midi.start(Arc::downgrade(self));
    }
    /// To be called before the last one lets go of the session, so that it ends there and not in between.
    pub fn stop_midi(&self) {
        self.midi.stop();
    }
    /// The devices that are there. Call it again and again: they're looked for while somebody wants to know, and as long
    /// as controls have one.
    pub fn midi_devices(&self) -> Vec<MidiDevice> {
        let mut state = lock(&self.midi.state);
        state.watched = Some(Instant::now());
        state.devices.clone()
    }
    /// The next thing that's pressed or moved on any device does nothing, but [`Session::learned_midi`] has it.
    pub fn learn_midi(&self, on: bool) {
        let mut state = lock(&self.midi.state);
        (state.learning, state.learned) = (on, None);
    }
    pub fn learned_midi(&self) -> Option<Midi> {
        lock(&self.midi.state).learned.take()
    }
}

fn run(session: &Weak<Session>, state: &Mutex<State>, stop: &AtomicBool) {
    let (sender, receiver): (Sender<(usize, Message)>, Receiver<_>) = channel();
    let mut ports: Option<Ports> = None;
    let mut hands = Hands::default();
    let (mut looked, mut told): (Option<Instant>, Instant) = (None, Instant::now());
    while !stop.load(SeqCst) {
        let message = match receiver.recv_timeout(TELL) {
            Ok(message) => Some(message),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let Some(session) = session.upgrade() else { return };
        if let (Some((id, message)), Some(ports)) = (message, &ports)
            && let Some(heard) = ports.name(id).and_then(|name| Heard::of(name, message))
        {
            let mut state = lock(state);
            if state.learning {
                // letting go of what was pressed before isn't meant
                if heard.value > 0 {
                    (state.learning, state.learned) = (false, Some(heard.midi));
                }
            } else {
                drop(state);
                hands.heard(&heard, &session);
            }
        }
        if looked.is_none_or(|l| l.elapsed() >= LOOK) {
            looked = Some(Instant::now());
            let watched = lock(state).watched.is_some_and(|w| w.elapsed() < WATCHED);
            let controls = session.layout().controls;
            let used = controls.iter().filter_map(|c| c.midi.as_ref()).map(|m| m.device.as_str());
            let used: Vec<&str> = used.collect();
            // on Windows only one program can have a device, so others can while nothing here uses it
            let wanted = |name: &str| watched || used.contains(&name);
            if watched || !used.is_empty() {
                let ports = ports.get_or_insert_with(|| Ports::new(sender.clone()));
                for new in ports.look(wanted) {
                    hands.forget(&new);
                }
                lock(state).devices = ports.devices();
            } else {
                ports = None;
            }
        }
        if told.elapsed() >= TELL {
            told = Instant::now();
            if let Some(ports) = &ports {
                hands.news(&session).iter().for_each(|(device, message)| ports.send(device, message));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(bytes: &[u8]) -> Vec<Message> {
        let mut all = vec![];
        messages(bytes, |m| all.push(m));
        all
    }

    #[test]
    fn messages_are_found_among_bytes() {
        assert_eq!(all(&[0x90, 60, 100, 0xb1, 7, 64]), [[0x90, 60, 100], [0xb1, 7, 64]]);
        // the status isn't always said again, and the time can be told in between
        assert_eq!(all(&[0xb0, 7, 1, 7, 0xf8, 2]), [[0xb0, 7, 1], [0xb0, 7, 2]]);
        assert_eq!(all(&[0xc2, 5, 0xf0, 1, 2, 3, 0xf7, 9, 0xe0, 0, 64]), [[0xc2, 5, 0], [0xe0, 0, 64]]);
        assert_eq!(all(&[1, 2, 0x90, 60]), [[0; 3]; 0]);
    }

    #[test]
    fn what_is_heard_is_told_the_same_way() {
        for message in [[0x91, 36, 127], [0xbf, 7, 3], [0xe0, 127, 127]] {
            let heard = Heard::of("x", message).unwrap();
            assert_eq!(heard.midi.message(heard.value), Some(message));
            heard.midi.check().unwrap();
        }
        let text = |m| Heard::of("x", m).unwrap().midi.text();
        assert_eq!(text([0x90, 36, 1]), "Note C2, channel 1");
        assert_eq!(text([0xb1, 7, 1]), "Control 7, channel 2");
        assert_eq!(text([0xc0, 1, 0]), "Program 2, channel 1");
        assert_eq!(Heard::of("x", [0x80, 36, 64]).unwrap().value, 0);
        assert_eq!(Heard::of("x", [0xd0, 36, 64]), None);
    }
}

//! MIDI devices on Windows, with its multimedia functions. Only one program at a time can have most of them.

use super::{Message, MidiDevice};
use std::collections::HashMap;
use std::sync::mpsc::Sender;
use windows::Win32::Media::Audio::*;

const DATA: u32 = 0x3c3;

struct Input {
    handle: HMIDIIN,
    /// Its name, and which one it is of those with the same
    who: (String, usize),
    id: usize,
    /// For `read`, so it must stay where it is
    _context: Box<(usize, Sender<(usize, Message)>)>,
}
impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: it's open, and after this `read` isn't called any more
        unsafe {
            let _ = midiInReset(self.handle);
            let _ = midiInClose(self.handle);
        }
    }
}
struct Output(HMIDIOUT);
impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: it's open
        unsafe {
            let _ = midiOutClose(self.0);
        }
    }
}

/// Calls come from a thread of the system's.
unsafe extern "system" fn read(_: HMIDIIN, what: u32, context: usize, message: usize, _: usize) {
    if what == DATA {
        // SAFETY: it's the one in `Input`, which closes the device before it's gone
        let (id, sender) = unsafe { &*(context as *const (usize, Sender<(usize, Message)>)) };
        let [status, a, b, _] = (message as u32).to_le_bytes();
        let _ = sender.send((*id, [status, a, b]));
    }
}

fn text(name: &[u16]) -> String {
    let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..end])
}
fn inputs() -> Vec<String> {
    // SAFETY: they only write what they're given room for
    let all = (0..unsafe { midiInGetNumDevs() }).map(|i| unsafe {
        let mut caps = MIDIINCAPSW::default();
        midiInGetDevCapsW(i as usize, &mut caps, size_of::<MIDIINCAPSW>() as u32);
        let name = caps.szPname;
        text(&name)
    });
    all.collect()
}
/// By the names of their inputs: the other ends of a device's further ones are called MIDIOUT2 (...), MIDIIN2 (...).
fn outputs() -> Vec<String> {
    // SAFETY: they only write what they're given room for
    let all = (0..unsafe { midiOutGetNumDevs() }).map(|i| unsafe {
        let mut caps = MIDIOUTCAPSW::default();
        midiOutGetDevCapsW(i as usize, &mut caps, size_of::<MIDIOUTCAPSW>() as u32);
        let name = caps.szPname;
        let name = text(&name);
        // names are cut off after 31 characters, and one that's longer has lost its last
        match name.strip_prefix("MIDIOUT") {
            Some(rest) => format!("MIDIIN{rest}"),
            None => name,
        }
    });
    all.collect()
}

pub struct Ports {
    sender: Sender<(usize, Message)>,
    next: usize,
    inputs: Vec<Input>,
    outputs: HashMap<String, Output>,
    devices: Vec<MidiDevice>,
}

impl Ports {
    pub fn new(sender: Sender<(usize, Message)>) -> Self {
        Self { sender, next: 1, inputs: vec![], outputs: HashMap::new(), devices: vec![] }
    }
    /// Listens to the devices that are wanted, and returns the new ones.
    pub fn look(&mut self, wanted: impl Fn(&str) -> bool) -> Vec<String> {
        let (names, outs) = (inputs(), outputs());
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut all = vec![];
        for (place, name) in names.iter().enumerate().filter(|(_, n)| !n.is_empty() && wanted(n)) {
            let number = seen.entry(name).or_default();
            all.push((place, (name.clone(), *number)));
            *number += 1;
        }
        self.inputs.retain(|i| all.iter().any(|(_, who)| *who == i.who));
        self.outputs.retain(|name, _| names.contains(name) && wanted(name));
        let mut new = vec![];
        for (place, who) in all {
            if self.inputs.iter().any(|i| i.who == who) {
                continue;
            }
            let (id, mut handle) = (self.next, HMIDIIN::default());
            let context = Box::new((id, self.sender.clone()));
            // SAFETY: the context lives until the device is closed
            let opened = unsafe {
                let (call, context) = (read as *const () as usize, &raw const *context as usize);
                midiInOpen(&mut handle, place as u32, call, context, CALLBACK_FUNCTION) == 0
            };
            // another program may have it: it's tried again the next time
            if !opened {
                continue;
            }
            self.next += 1;
            new.push(who.0.clone());
            self.inputs.push(Input { handle, who, id, _context: context });
            // SAFETY: it's open
            unsafe {
                let _ = midiInStart(handle);
            }
        }
        for (place, name) in outs.iter().enumerate().filter(|(_, n)| names.contains(n) && wanted(n)) {
            if !self.outputs.contains_key(name) {
                let mut handle = HMIDIOUT::default();
                // SAFETY: there's nothing to call back
                if unsafe { midiOutOpen(&mut handle, place as u32, 0, 0, CALLBACK_NULL) } == 0 {
                    self.outputs.insert(name.clone(), Output(handle));
                    new.push(name.clone());
                }
            }
        }
        self.devices.clear();
        for input in &self.inputs {
            let name = &input.who.0;
            if !self.devices.iter().any(|d| d.name == *name) {
                self.devices.push(MidiDevice { name: name.clone(), listens: outs.contains(name) });
            }
        }
        new
    }
    pub fn name(&self, id: usize) -> Option<&str> {
        self.inputs.iter().find(|i| i.id == id).map(|i| i.who.0.as_str())
    }
    pub fn devices(&self) -> Vec<MidiDevice> {
        self.devices.clone()
    }
    pub fn send(&self, device: &str, [status, a, b]: &Message) {
        if let Some(output) = self.outputs.get(device) {
            // SAFETY: it's open
            unsafe {
                let _ = midiOutShortMsg(output.0, u32::from_le_bytes([*status, *a, *b, 0]));
            }
        }
    }
}

//! MIDI devices on the Mac, with Core MIDI.

use super::{Message, MidiDevice, messages};
use objc2_core_foundation::{CFRetained, CFRunLoop, CFString, kCFRunLoopDefaultMode};
use std::ffi::c_void;
use std::ptr::{NonNull, null};
use std::sync::mpsc::Sender;

type Object = u32;
type Read = unsafe extern "C" fn(*const u8, *mut c_void, *mut c_void);

#[link(name = "CoreMIDI", kind = "framework")]
unsafe extern "C" {
    static kMIDIPropertyName: &'static CFString;
    static kMIDIPropertyDisplayName: &'static CFString;
    static kMIDIPropertyOffline: &'static CFString;
    fn MIDIClientCreate(name: &CFString, notify: *const c_void, context: *const c_void, client: *mut Object) -> i32;
    fn MIDIClientDispose(client: Object) -> i32;
    fn MIDIInputPortCreate(client: Object, name: &CFString, read: Read, context: *mut c_void, port: *mut Object)
    -> i32;
    fn MIDIOutputPortCreate(client: Object, name: &CFString, port: *mut Object) -> i32;
    fn MIDIPortConnectSource(port: Object, source: Object, context: *mut c_void) -> i32;
    fn MIDIPortDisconnectSource(port: Object, source: Object) -> i32;
    fn MIDIGetNumberOfSources() -> usize;
    fn MIDIGetSource(index: usize) -> Object;
    fn MIDIGetNumberOfDestinations() -> usize;
    fn MIDIGetDestination(index: usize) -> Object;
    fn MIDIEndpointGetEntity(endpoint: Object, entity: *mut Object) -> i32;
    fn MIDIEntityGetDevice(entity: Object, device: *mut Object) -> i32;
    fn MIDIObjectGetStringProperty(object: Object, name: &CFString, text: *mut *const CFString) -> i32;
    fn MIDIObjectGetIntegerProperty(object: Object, name: &CFString, value: *mut i32) -> i32;
    fn MIDISend(port: Object, destination: Object, packets: *const u8) -> i32;
}

/// Calls come from a thread of Core MIDI's.
unsafe extern "C" fn read(list: *const u8, context: *mut c_void, source: *mut c_void) {
    // SAFETY: it's the sender in `Ports`, which ends the calls before it's gone
    let sender = unsafe { &*context.cast::<Sender<(usize, Message)>>() };
    // SAFETY: a list is a count of 4 bytes, and packets of 8 bytes of time, 2 of length and the data. On ARM each
    // begins at a multiple of 4.
    unsafe {
        let count = list.cast::<u32>().read_unaligned();
        let mut packet = list.add(4);
        for _ in 0..count {
            let length = packet.add(8).cast::<u16>().read_unaligned().into();
            let data = std::slice::from_raw_parts(packet.add(10), length);
            messages(data, |m| {
                // it's gone only when nobody wants to hear it
                let _ = sender.send((source as usize, m));
            });
            packet = packet.add(10 + length);
            if cfg!(target_arch = "aarch64") {
                packet = packet.add(packet.align_offset(4));
            }
        }
    }
}

fn text(object: Object, property: &CFString) -> Option<String> {
    let mut text = null();
    // SAFETY: the text is ours to release
    let text = unsafe {
        MIDIObjectGetStringProperty(object, property, &mut text);
        CFRetained::from_raw(NonNull::new(text.cast_mut())?)
    };
    Some(text.to_string())
}
/// That of the device, as its ends often have different ones. Those that programs make are devices themselves.
fn name(end: Object) -> Option<String> {
    let (mut entity, mut device) = (0, 0);
    // SAFETY: both only write a number
    let found =
        unsafe { MIDIEndpointGetEntity(end, &mut entity) == 0 && MIDIEntityGetDevice(entity, &mut device) == 0 };
    // SAFETY: constants of the system
    let (plain, display) = unsafe { (kMIDIPropertyName, kMIDIPropertyDisplayName) };
    let name = if found && device != 0 { text(device, plain) } else { None };
    name.or_else(|| text(end, display)).filter(|n| !n.is_empty())
}
fn is_there(end: Object) -> bool {
    let mut offline = 0;
    // SAFETY: it only writes a number
    unsafe { MIDIObjectGetIntegerProperty(end, kMIDIPropertyOffline, &mut offline) };
    offline == 0
}

pub struct Ports {
    client: Object,
    input: Object,
    output: Object,
    sources: Vec<(Object, String)>,
    destinations: Vec<(Object, String)>,
    /// For `read`, so it must stay where it is
    _sender: Box<Sender<(usize, Message)>>,
}

impl Ports {
    /// To be used only on the thread it's made on: that one hears what comes and goes, in `look`.
    pub fn new(sender: Sender<(usize, Message)>) -> Self {
        let (mut client, mut input, mut output) = (0, 0, 0);
        let sender = Box::new(sender);
        let (context, name) = ((&raw const *sender).cast_mut().cast(), CFString::from_str("Busmix"));
        // SAFETY: the sender lives as long as the client. What can't be made stays 0, and then there are no devices.
        unsafe {
            MIDIClientCreate(&name, null(), null(), &mut client);
            MIDIInputPortCreate(client, &name, read, context, &mut input);
            MIDIOutputPortCreate(client, &name, &mut output);
        }
        Self { client, input, output, sources: vec![], destinations: vec![], _sender: sender }
    }
    /// Listens to the devices that are wanted, and returns the new ones.
    pub fn look(&mut self, wanted: impl Fn(&str) -> bool) -> Vec<String> {
        // SAFETY: the mode is a constant. Without this, the lists stay as they were at first.
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.0, false);
        let all = |count: usize, get: unsafe extern "C" fn(usize) -> Object| {
            // SAFETY: one that isn't there any more is 0
            let ends = (0..count).map(|i| unsafe { get(i) }).filter(|e| *e != 0 && is_there(*e));
            ends.filter_map(|e| Some((e, name(e)?))).collect::<Vec<_>>()
        };
        // SAFETY: these only count
        let (sources, destinations) = unsafe { (MIDIGetNumberOfSources(), MIDIGetNumberOfDestinations()) };
        self.destinations = all(destinations, MIDIGetDestination);
        let mut sources = all(sources, MIDIGetSource);
        sources.retain(|(_, name)| wanted(name));
        for (end, _) in self.sources.iter().filter(|s| !sources.contains(s)) {
            // SAFETY: it was connected
            unsafe { MIDIPortDisconnectSource(self.input, *end) };
        }
        let new: Vec<_> = sources.iter().filter(|s| !self.sources.contains(s)).cloned().collect();
        for (end, _) in &new {
            // SAFETY: the context is only a number
            unsafe { MIDIPortConnectSource(self.input, *end, *end as usize as *mut c_void) };
        }
        self.sources = sources;
        new.into_iter().map(|(_, name)| name).collect()
    }
    pub fn name(&self, id: usize) -> Option<&str> {
        self.sources.iter().find(|(end, _)| *end as usize == id).map(|(_, name)| name.as_str())
    }
    pub fn devices(&self) -> Vec<MidiDevice> {
        let mut devices: Vec<MidiDevice> = vec![];
        for (_, name) in &self.sources {
            if !devices.iter().any(|d| d.name == *name) {
                let listens = self.destinations.iter().any(|(_, n)| n == name);
                devices.push(MidiDevice { name: name.clone(), listens });
            }
        }
        devices
    }
    pub fn send(&self, device: &str, message: &Message) {
        // a list with one packet, for now
        let mut list = [0u8; 20];
        list[0] = 1;
        list[12] = 3;
        list[14..17].copy_from_slice(message);
        for (end, _) in self.destinations.iter().filter(|(_, n)| n == device) {
            // SAFETY: the list is whole, as `read` explains
            unsafe { MIDISend(self.output, *end, list.as_ptr()) };
        }
    }
}
impl Drop for Ports {
    fn drop(&mut self) {
        // SAFETY: with the client, its ports end
        unsafe { MIDIClientDispose(self.client) };
    }
}

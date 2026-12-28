//! Virtual devices: emulated USB Audio 2.0 devices that usbip-win2 plugs in, and Windows' own USB audio driver runs.

use crate::stream::{Activity, Backend, InputFn, OutputFn, Stream, scratch};
use crate::{Cable, RATE, Result, VIRTUAL};
use busmix_engine::{Frame, MAX_BLOCK, now_ns};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use usbip_audio::uac2::{Uac2Config, Uac2Device, Uac2Streams};
use usbip_audio::{IsoEndpoint, IsoTiming, MonotonicClock, Notifier, Server, Setup, Speed, UsbDevice, usbip_exe};

const SCALE: f32 = i32::MAX as f32;
/// A device that returns sooner than this can be invalidated by Windows while it's still removing the old one.
const PAUSE: Duration = Duration::from_millis(500);

fn name(cable: Cable) -> String {
    match cable {
        Cable::Microphone(n) => format!("Busmix B{}", n + 1),
        Cable::Output(n) => format!("Busmix In {}", n + 1),
    }
}
fn index(cable: Cable) -> usize {
    match cable {
        Cable::Microphone(n) => n,
        Cable::Output(n) => VIRTUAL + n,
    }
}

/// By the name Windows gives the endpoint, e.g. "Microphone (Busmix B1)".
pub fn is_own(endpoint: &str) -> bool {
    (0..VIRTUAL)
        .flat_map(|n| [Cable::Microphone(n), Cable::Output(n)])
        .any(|c| endpoint.contains(&format!("({})", name(c))) || endpoint.contains(&format!("- {})", name(c))))
}

enum Callback {
    Input(InputFn),
    Output(OutputFn),
}

struct Streams {
    callback: Mutex<(Callback, Box<[Frame]>)>,
    activity: Arc<Activity>,
}

impl Uac2Streams for Streams {
    fn playback(&self, _: u64, samples: &[i32]) {
        // only one thread calls this, so the lock is always free
        let Ok(mut callback) = self.callback.try_lock() else { return };
        let (Callback::Input(f), block) = &mut *callback else { return };
        let now = now_ns();
        for samples in samples.chunks(2 * MAX_BLOCK) {
            let block = &mut block[..samples.len() / 2];
            for (frame, s) in block.iter_mut().zip(samples.as_chunks::<2>().0) {
                *frame = s.map(|s| s as f32 / SCALE);
            }
            self.activity.input(block);
            f(block, now);
        }
    }
    fn capture(&self, _: u64, samples: &mut [i32]) {
        let Ok(mut callback) = self.callback.try_lock() else { return };
        let (Callback::Output(f), block) = &mut *callback else { return };
        let now = now_ns();
        for samples in samples.chunks_mut(2 * MAX_BLOCK) {
            let block = &mut block[..samples.len() / 2];
            f(block, now);
            self.activity.output(block.len());
            for (frame, s) in block.iter().zip(samples.as_chunks_mut::<2>().0) {
                // the device has 24 bits; the conversion limits what's too loud
                *s = frame.map(|x| (x * SCALE) as i32 & !0xff);
            }
        }
    }
}

/// Makes a device call its microphone or speaker a line connector. Windows removes "noise" from what it takes for a
/// microphone, which ruins music.
struct Line<D>(D);

/// Changes the terminals in a configuration descriptor, which may be cut short.
fn line_terminals(mut configuration: Vec<u8>) -> Vec<u8> {
    const LINE: [u8; 2] = 0x0603u16.to_le_bytes();
    let mut at = 0;
    while let Some(&length) = configuration.get(at).filter(|l| **l > 0) {
        if let Some([_, 0x24, kind, _, low, high]) = configuration.get_mut(at..at + 6) {
            let is = u16::from_le_bytes([*low, *high]);
            // input terminals have 17 bytes and output terminals 12: others use the same numbers for something else
            if (*kind, length, is) == (2, 17, 0x0201) || (*kind, length, is) == (3, 12, 0x0301) {
                [*low, *high] = LINE;
            }
        }
        at += length as usize;
    }
    configuration
}

impl<D: UsbDevice> UsbDevice for Line<D> {
    fn configuration_descriptor(&self) -> Vec<u8> {
        line_terminals(self.0.configuration_descriptor())
    }
    fn control(&self, setup: Setup, data: &[u8]) -> std::result::Result<Vec<u8>, i32> {
        let answer = self.0.control(setup, data)?;
        // GET_DESCRIPTOR, configuration
        let configuration = (setup.request_type, setup.request, setup.value >> 8) == (0x80, 6, 2);
        Ok(if configuration { line_terminals(answer) } else { answer })
    }
    fn speed(&self) -> Speed {
        self.0.speed()
    }
    fn device_descriptor(&self) -> Vec<u8> {
        self.0.device_descriptor()
    }
    fn iso_endpoint(&self, address: u8) -> Option<IsoEndpoint> {
        self.0.iso_endpoint(address)
    }
    fn iso_out(&self, address: u8, timing: IsoTiming, packets: &[&[u8]]) {
        self.0.iso_out(address, timing, packets)
    }
    fn iso_in(&self, address: u8, timing: IsoTiming, capacity: &[usize], data: &mut Vec<u8>) -> Vec<usize> {
        self.0.iso_in(address, timing, capacity, data)
    }
    fn interrupt_endpoint(&self, address: u8) -> Option<Notifier> {
        self.0.interrupt_endpoint(address)
    }
    fn interrupt_in(&self, address: u8, capacity: usize) -> Option<Vec<u8>> {
        self.0.interrupt_in(address, capacity)
    }
}

fn server() -> Result<&'static Server> {
    static SERVER: OnceLock<std::result::Result<Server, String>> = OnceLock::new();
    let server = SERVER.get_or_init(|| Server::start(0, Arc::new(MonotonicClock::new())).map_err(|e| e.to_string()));
    server.as_ref().map_err(|e| format!("virtual devices: {e}"))
}

/// When each device was removed last.
fn removed() -> MutexGuard<'static, [Option<Instant>; 2 * VIRTUAL]> {
    static REMOVED: Mutex<[Option<Instant>; 2 * VIRTUAL]> = Mutex::new([None; 2 * VIRTUAL]);
    REMOVED.lock().unwrap_or_else(|e| e.into_inner())
}

struct Attached {
    exe: std::path::PathBuf,
    port: u32,
    bus_id: String,
    cable: Cable,
}

impl Backend for Attached {
    fn failure(&mut self) -> Option<String> {
        None
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        let _ = usbip_exe::detach(&self.exe, self.port);
        if let Ok(server) = server() {
            // also unplugs it, should that have failed
            server.remove(&self.bus_id);
        }
        removed()[index(self.cable)] = Some(Instant::now());
    }
}

fn config(cable: Cable) -> Uac2Config {
    let (name, microphone) = (name(cable), matches!(cable, Cable::Microphone(_)));
    Uac2Config {
        vendor_id: 0x1209,
        // pid.codes' ID for private tests: a release needs its own
        product_id: 0x0001,
        bcd_device: 0x0100,
        manufacturer: "Busmix".into(),
        // Windows remembers a device's kind by it
        serial: name.to_lowercase().replace(' ', "-") + "-line",
        product: name,
        sample_rate: RATE,
        playback_channels: if microphone { 0 } else { 2 },
        capture_channels: if microphone { 2 } else { 0 },
        playback_name: None,
        capture_name: None,
        capture_connector: false,
        playback_volume: false,
    }
}

fn open(cable: Cable, callback: Callback) -> Result<Stream> {
    let exe = usbip_exe::find().ok_or("usbip-win2 isn't installed")?;
    let last = removed()[index(cable)];
    if let Some(left) = last.and_then(|t| PAUSE.checked_sub(t.elapsed())) {
        std::thread::sleep(left);
    }
    let activity = Arc::new(Activity::default());
    let streams = Streams { callback: Mutex::new((callback, scratch())), activity: activity.clone() };
    let server = server()?;
    let bus_id = format!("1-{}", index(cable) + 1);
    server.add(&bus_id, Arc::new(Line(Uac2Device::new(config(cable), streams)?)));
    let port = usbip_exe::attach(&exe, server.port(), &bus_id).inspect_err(|_| server.remove(&bus_id))?;
    let attached = Attached { exe, port, bus_id, cable };
    // Windows transfers audio only while an application uses the device
    Ok(Stream::new(RATE, activity, Box::new(attached)).may_idle())
}

/// Sends audio to one of our virtual microphones.
pub fn open_virtual_microphone(n: usize, make: impl FnOnce(u32) -> OutputFn) -> Result<Stream> {
    open(Cable::Microphone(n), Callback::Output(make(RATE)))
}
/// Gets what applications play to one of our virtual outputs.
pub fn open_virtual_output(n: usize, make: impl FnOnce(u32) -> InputFn) -> Result<Stream> {
    open(Cable::Output(n), Callback::Input(make(RATE)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminals_become_line_connectors_and_nothing_else_changes() {
        for microphone in [true, false] {
            let callback = Mutex::new((Callback::Input(Box::new(|_, _| ())), scratch()));
            let streams = Streams { callback, activity: Default::default() };
            let config = config(if microphone { Cable::Microphone(0) } else { Cable::Output(0) });
            let device = Uac2Device::new(config, streams).unwrap();
            let before = device.configuration_descriptor();
            let after = Line(device).configuration_descriptor();
            assert_eq!(before.len(), after.len());
            let changed: Vec<_> = (0..before.len()).filter(|i| before[*i] != after[*i]).collect();
            assert_eq!(changed.len(), 2, "{changed:?}");
            assert_eq!(after[changed[0]..=changed[1]], [0x03, 0x06]);
            // any cut must be harmless
            (0..before.len()).for_each(|n| drop(line_terminals(before[..n].to_vec())));
        }
    }
}

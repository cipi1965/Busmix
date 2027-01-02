//! Virtual devices: emulated USB Audio 2.0 devices that usbip-win2 plugs in, and Windows' own USB audio driver runs.

use super::{usbip, wasapi};
use crate::stream::{Activity, Backend, InputFn, OutputFn, Shape, Stream, scratch};
use crate::{Cable, Result, Sound};
use busmix_engine::{Frame, MAX_BLOCK, now_ns};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use usbip_audio::uac2::{Uac2Config, Uac2Device, Uac2Streams};
use usbip_audio::{IsoEndpoint, IsoTiming, MonotonicClock, Notifier, Server, Setup, Speed, UsbDevice, usbip_exe};

const SCALE: f32 = i32::MAX as f32;
/// A device that returns sooner than this can be invalidated by Windows while it's still removing the old one.
const PAUSE: Duration = Duration::from_millis(500);

const VENDOR: u16 = 0x1209;
/// pid.codes' ID for private tests: a release needs its own
const PRODUCT: u16 = 0x0001;

/// Windows remembers a device's kind by it, and whether it has a volume.
fn serial(id: &str, volume: bool) -> String {
    format!("{id}-{}", if volume { "volume" } else { "line" })
}

/// Whether one of ours, by the path of its USB interface, e.g. `USB\VID_1209&PID_0001&MI_00\7&...`
pub fn is_own(path: &str) -> bool {
    path.to_ascii_uppercase().contains(&format!("VID_{VENDOR:04X}&PID_{PRODUCT:04X}"))
}

fn is_called(endpoint: &wasapi::Endpoint, id: &str, volume: bool) -> bool {
    // Windows' own spelling of the USB device's path is in capitals
    endpoint.usb_device.to_ascii_uppercase().ends_with(&format!("\\{}", serial(id, volume)).to_ascii_uppercase())
}

/// Whether an endpoint is the one of a device with this ID.
pub fn belongs(endpoint: &wasapi::Endpoint, id: &str) -> bool {
    [false, true].iter().any(|volume| is_called(endpoint, id, *volume))
}

/// The ID of the output with a volume that applications see, if it's there. The one without is about to go.
pub fn output_of(cable: &str) -> Option<String> {
    wasapi::own_endpoints().ok()?.into_iter().find(|e| is_called(e, cable, true)).map(|e| e.id)
}
pub fn is_own_output(id: &str) -> bool {
    wasapi::own_endpoints().is_ok_and(|all| all.iter().any(|e| e.id == id))
}

pub fn installed() -> bool {
    usbip_exe::find().is_some()
}

/// Gives the devices their names, and tells Windows their format, as it remembers the one a device had before. They come
/// and go with their streams, and Windows takes a moment to set up a new one: until then the answer is false.
pub fn set_cables(cables: &[Cable], rate: u32) -> Result<bool> {
    let endpoints = wasapi::own_endpoints()?;
    let mut all = true;
    for cable in cables {
        match endpoints.iter().find(|e| belongs(e, &cable.id)) {
            Some(endpoint) if (endpoint.rate, endpoint.channels) != (rate, cable.channels as u32) => {
                // or it's still the device from before the change
                wasapi::set_format(&endpoint.id, cable.channels, rate)?;
                all = false;
            }
            Some(endpoint) if endpoint.name != cable.name => wasapi::rename(&endpoint.id, &cable.name)?,
            Some(_) => {}
            None => all = false,
        }
    }
    Ok(all)
}

enum Callback {
    Input(InputFn),
    Output(OutputFn),
}

struct Streams {
    callback: Mutex<(Callback, Box<[Frame]>)>,
    pairs: usize,
    activity: Arc<Activity>,
}

impl Uac2Streams for Streams {
    fn playback(&self, _: u64, samples: &[i32]) {
        // only one thread calls this, so the lock is always free
        let Ok(mut callback) = self.callback.try_lock() else { return };
        let (Callback::Input(f), block) = &mut *callback else { return };
        let now = now_ns();
        for samples in samples.chunks(2 * MAX_BLOCK * self.pairs) {
            let block = &mut block[..samples.len() / 2];
            for (frame, s) in block.iter_mut().zip(samples.as_chunks::<2>().0) {
                *frame = s.map(|s| s as f32 / SCALE);
            }
            self.activity.input(block, self.pairs);
            f(block, now);
        }
    }
    fn capture(&self, _: u64, samples: &mut [i32]) {
        let Ok(mut callback) = self.callback.try_lock() else { return };
        let (Callback::Output(f), block) = &mut *callback else { return };
        let now = now_ns();
        for samples in samples.chunks_mut(2 * MAX_BLOCK * self.pairs) {
            let block = &mut block[..samples.len() / 2];
            f(block, now);
            self.activity.output(block.len() / self.pairs);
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

/// When each device was removed last, by its ID.
fn removed() -> MutexGuard<'static, HashMap<String, Instant>> {
    static REMOVED: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    REMOVED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

struct Attached {
    exe: std::path::PathBuf,
    port: u32,
    bus_id: String,
    id: String,
}

impl Backend for Attached {
    fn failure(&mut self) -> Option<String> {
        None
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        let _ = usbip::detach(&self.exe, self.port);
        if let Ok(server) = server() {
            // also unplugs it, should that have failed
            server.remove(&self.bus_id);
        }
        removed().insert(std::mem::take(&mut self.id), Instant::now());
    }
}

fn config(id: &str, microphone: bool, volume: bool, shape: Shape) -> Uac2Config {
    let channels = shape.channels as u16;
    Uac2Config {
        vendor_id: VENDOR,
        product_id: PRODUCT,
        bcd_device: 0x0100,
        manufacturer: "Busmix".into(),
        serial: serial(id, volume),
        // Windows shows it in brackets after the name, and never changes it
        product: "Busmix".into(),
        sample_rate: shape.rate,
        playback_channels: if microphone { 0 } else { channels },
        capture_channels: if microphone { channels } else { 0 },
        playback_name: None,
        capture_name: None,
        capture_connector: false,
        // Windows leaves it to us then. The mixer follows what Windows shows.
        playback_volume: volume,
    }
}

fn open(id: &str, microphone: bool, volume: bool, shape: Shape, callback: Callback) -> Result<Stream> {
    let exe = usbip_exe::find().ok_or("usbip-win2 isn't installed")?;
    let last = removed().get(id).copied();
    if let Some(left) = last.and_then(|t| PAUSE.checked_sub(t.elapsed())) {
        std::thread::sleep(left);
    }
    let activity = Arc::new(Activity::default());
    let streams = Streams {
        callback: Mutex::new((callback, scratch(shape.pairs()))),
        pairs: shape.pairs(),
        activity: activity.clone(),
    };
    let server = server()?;
    // never the same again, so that nothing left of an earlier device is in the way
    static COUNT: AtomicU32 = AtomicU32::new(1);
    let bus_id = format!("1-{}", COUNT.fetch_add(1, Relaxed));
    server.add(&bus_id, Arc::new(Line(Uac2Device::new(config(id, microphone, volume, shape), streams)?)));
    let port = usbip::attach(&exe, server.port(), &bus_id).inspect_err(|_| server.remove(&bus_id))?;
    let attached = Attached { exe, port, bus_id, id: id.into() };
    // Windows transfers audio only while an application uses the device
    Ok(Stream::new(shape, activity, Box::new(attached)).may_idle())
}

/// Sends audio to one of our virtual microphones.
pub fn open_virtual_microphone(
    id: &str,
    channels: usize,
    sound: Sound,
    make: impl FnOnce(Shape) -> OutputFn,
) -> Result<Stream> {
    let shape = Shape::new(sound.rate, channels);
    open(id, true, false, shape, Callback::Output(make(shape)))
}
/// Gets what applications play to one of our virtual outputs.
pub fn open_virtual_output(
    id: &str,
    channels: usize,
    volume: bool,
    sound: Sound,
    make: impl FnOnce(Shape) -> InputFn,
) -> Result<Stream> {
    let shape = Shape::new(sound.rate, channels);
    open(id, false, volume, shape, Callback::Input(make(shape)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminals_become_line_connectors_and_nothing_else_changes() {
        let all = [(true, false, 2), (false, false, 2), (true, false, 8), (false, false, 6), (false, true, 2)];
        for (microphone, volume, channels) in all {
            let shape = Shape::new(96_000, channels);
            let callback = Mutex::new((Callback::Input(Box::new(|_, _| ())), scratch(shape.pairs())));
            let streams = Streams { callback, pairs: shape.pairs(), activity: Default::default() };
            let config = config("test", microphone, volume, shape);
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

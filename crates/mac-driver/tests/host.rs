//! Plays the part of Core Audio: makes the calls it would make, and some it shouldn't.
//!
//! Set `BUSMIX_BUNDLE` to a built Busmix.driver to load that as a plug-in, the way macOS does, instead of the crate.
#![cfg(target_os = "macos")]

use busmix_mac_driver::abi::*;
use busmix_mac_driver::host::Host;
use busmix_mac_driver::{LIST, MAX};
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::{CFRetained, CFString, CFType};
use std::ffi::c_void;
use std::ptr::{NonNull, null, null_mut};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

type Driver = *const *const Interface;

const RATE: f64 = busmix_mac_driver::RATE as f64;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFUUIDCreateFromUUIDBytes(allocator: *const c_void, bytes: InterfaceId) -> *const c_void;
    fn CFURLCreateFromFileSystemRepresentation(a: *const c_void, path: *const u8, len: isize, dir: u8)
    -> *const c_void;
    fn CFPlugInCreate(allocator: *const c_void, url: *const c_void) -> *const c_void;
    fn CFPlugInFindFactoriesForPlugInTypeInPlugIn(kind: *const c_void, plug_in: *const c_void) -> *const c_void;
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFPlugInInstanceCreate(a: *const c_void, factory: *const c_void, kind: *const c_void) -> *const c_void;
    fn mach_absolute_time() -> u64;
}

fn uuid(bytes: Uuid) -> *const c_void {
    unsafe { CFUUIDCreateFromUUIDBytes(null(), InterfaceId(bytes)) }
}

/// The cables all tests start with: ID, name, microphone.
const CABLES: [(&str, &str, bool); 4] =
    [("b1", "Call mic", true), ("b2", "Recording", true), ("in1", "Music", false), ("in2", "Giochi é 🎮", false)];

fn text_of(cables: &[(&str, &str, bool)]) -> String {
    cables.iter().map(|(id, name, mic)| format!("{}\t{id}\t{name}\n", if *mic { "mic" } else { "out" })).collect()
}

/// What the plug-in told its host: (object, selector) and the stored list.
static TOLD: Mutex<Vec<(u32, u32)>> = Mutex::new(vec![]);
static STORED: Mutex<String> = Mutex::new(String::new());

unsafe extern "C" fn properties_changed(
    _: *const Host,
    object: u32,
    n: u32,
    addresses: *const AudioObjectPropertyAddress,
) -> i32 {
    let addresses = unsafe { std::slice::from_raw_parts(addresses, n as usize) };
    // like Core Audio, ask for the new value from within
    // (the answer may be from after another change, so its size isn't certain)
    let (d, i) = driver();
    for a in addresses {
        let (mut buffer, mut used) = ([0u64; 4 * MAX], 0);
        unsafe {
            let out = buffer.as_mut_ptr().cast();
            let e = (i.get_property_data)(d, object, 0, a, 0, null(), size_of_val(&buffer) as u32, &mut used, out);
            if e == 0 && [LIST, kAudioObjectPropertyName].contains(&a.mSelector) {
                drop(NonNull::new(buffer[0] as *mut CFString).map(|t| CFRetained::from_raw(t)));
            }
        }
    }
    TOLD.lock().unwrap().extend(addresses.iter().map(|a| (object, a.mSelector)));
    0
}
unsafe extern "C" fn copy_from_storage(_: *const Host, key: *const CFString, out: *mut *const CFType) -> i32 {
    assert_eq!(unsafe { &*key }.to_string(), "cables");
    // the first start finds what an earlier one left
    let text = CFString::from_str(&text_of(&CABLES[..1]));
    unsafe { *out = CFRetained::into_raw(text).as_ptr().cast() };
    0
}
unsafe extern "C" fn write_to_storage(_: *const Host, key: *const CFString, value: *const CFType) -> i32 {
    assert_eq!(unsafe { &*key }.to_string(), "cables");
    *STORED.lock().unwrap() = unsafe { &*value }.downcast_ref::<CFString>().unwrap().to_string();
    0
}
unsafe extern "C" fn delete_from_storage(_: *const Host, _: *const CFString) -> i32 {
    panic!("nothing is deleted")
}
unsafe extern "C" fn request_configuration_change(_: *const Host, id: u32, action: u64, _: *mut c_void) -> i32 {
    // Core Audio does it later, on a thread of its own
    ASKED.lock().unwrap().push((id, action));
    0
}
static ASKED: Mutex<Vec<(u32, u64)>> = Mutex::new(vec![]);
static HOST: Host =
    Host { properties_changed, copy_from_storage, write_to_storage, delete_from_storage, request_configuration_change };

fn set_text(text: &str) -> i32 {
    set_text_as(0, text)
}
/// As the program with this process ID
fn set_text_as(process: i32, text: &str) -> i32 {
    let (d, i) = driver();
    let text = CFString::from_str(text);
    let data: *const CFString = &*text;
    let a = address(LIST, GLOBAL);
    unsafe { (i.set_property_data)(d, 1, process, &a, 0, null(), 8, (&raw const data).cast()) }
}

/// The plug-in for one test at a time, with the usual cables.
struct Lease(#[allow(dead_code)] MutexGuard<'static, ()>);
fn lease() -> Lease {
    static ONE: Mutex<()> = Mutex::new(());
    let guard = ONE.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(set_text(&text_of(&CABLES)), 0);
    Lease(guard)
}

/// The plug-in, initialised once like in Core Audio.
fn driver() -> (Driver, &'static Interface) {
    static DRIVER: OnceLock<usize> = OnceLock::new();
    let driver = *DRIVER.get_or_init(|| unsafe {
        let kind = uuid(TYPE_ID);
        let unknown = match std::env::var("BUSMIX_BUNDLE") {
            Ok(path) => {
                let url = CFURLCreateFromFileSystemRepresentation(null(), path.as_ptr(), path.len() as isize, 1);
                let bundle = CFPlugInCreate(null(), url);
                assert!(!bundle.is_null(), "{path} is not a plug-in");
                let factories = CFPlugInFindFactoriesForPlugInTypeInPlugIn(kind, bundle);
                assert_eq!(CFArrayGetCount(factories), 1, "factories for the audio server type");
                CFPlugInInstanceCreate(null(), CFArrayGetValueAtIndex(factories, 0), kind)
            }
            Err(_) => busmix_driver_factory(null(), kind),
        } as Driver;
        assert!(!unknown.is_null(), "the factory made nothing");
        let mut driver: Driver = null();
        assert_eq!(((**unknown).query_interface)(unknown, InterfaceId(DRIVER_ID), &mut driver), 0);
        ((**unknown).release)(unknown);
        assert_eq!(((**driver).initialize)(driver, &HOST), 0);
        let (mut size, mut left) = (0, null::<c_void>());
        let a = address(LIST, GLOBAL);
        let e = ((**driver).get_property_data)(driver, 1, 0, &a, 0, null(), 8, &mut size, (&raw mut left).cast());
        assert_eq!((e, size), (0, 8));
        let left = CFRetained::from_raw(NonNull::new(left.cast_mut().cast::<CFString>()).unwrap());
        assert_eq!(left.to_string(), text_of(&CABLES[..1]), "cables from before");
        driver as usize
    }) as Driver;
    (driver, unsafe { &**driver })
}

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain }
}
const GLOBAL: u32 = kAudioObjectPropertyScopeGlobal;
const INPUT: u32 = kAudioObjectPropertyScopeInput;
const OUTPUT: u32 = kAudioObjectPropertyScopeOutput;

/// Reads a property like the host: its size first, then the data.
fn read(object: u32, selector: u32, scope: u32) -> Result<Vec<u8>, i32> {
    let (d, i) = driver();
    let a = address(selector, scope);
    unsafe {
        let mut size = 0;
        match (i.get_property_data_size)(d, object, 0, &a, 0, null(), &mut size) {
            0 => {}
            e => return Err(e),
        }
        assert_eq!((i.has_property)(d, object, 0, &a), 1);
        // guard bytes after the buffer must survive
        let mut data = vec![0xa5u8; size as usize + 16];
        let mut used = 0;
        match (i.get_property_data)(d, object, 0, &a, 0, null(), size, &mut used, data.as_mut_ptr().cast()) {
            0 => {}
            e => return Err(e),
        }
        assert_eq!(used, size, "{selector:#x} of {object}");
        assert!(data[size as usize..].iter().all(|b| *b == 0xa5), "{selector:#x} of {object} wrote too much");
        data.truncate(size as usize);
        Ok(data)
    }
}
fn values<T: Copy>(object: u32, selector: u32, scope: u32) -> Vec<T> {
    let data = read(object, selector, scope).unwrap_or_else(|e| panic!("{selector:#x} of {object}: error {e:#x}"));
    assert_eq!(data.len() % size_of::<T>(), 0);
    data.chunks_exact(size_of::<T>()).map(|c| unsafe { c.as_ptr().cast::<T>().read_unaligned() }).collect()
}
fn value<T: Copy>(object: u32, selector: u32) -> T {
    let all = values(object, selector, GLOBAL);
    assert_eq!(all.len(), 1);
    all[0]
}
fn string(object: u32, selector: u32) -> String {
    let raw: *mut CFString = value(object, selector);
    unsafe { CFRetained::from_raw(NonNull::new(raw).unwrap()) }.to_string()
}
fn device(uid: &str) -> u32 {
    let (d, i) = driver();
    let text = CFString::from_str(uid);
    let qualifier: *const CFString = &*text;
    let (mut id, mut used) = (0u32, 0);
    let a = address(kAudioPlugInPropertyTranslateUIDToDevice, GLOBAL);
    let e = unsafe {
        (i.get_property_data)(d, 1, 0, &a, 8, (&raw const qualifier).cast(), 4, &mut used, (&raw mut id).cast())
    };
    assert_eq!((e, used), (0, 4));
    id
}

#[test]
fn every_device_is_described_completely() {
    let _lease = lease();
    let devices: Vec<u32> = values(1, kAudioPlugInPropertyDeviceList, GLOBAL);
    assert_eq!(devices.len(), CABLES.len() * 2);
    assert_eq!(value::<u32>(1, kAudioObjectPropertyClass), kAudioPlugInClassID);
    let mut uids = vec![];
    for id in devices {
        let uid = string(id, kAudioDevicePropertyDeviceUID);
        assert_eq!(device(&uid), id);
        let hidden = uid.ends_with(":mixer");
        let input = uid.starts_with("busmix:b") != hidden;
        let cable = CABLES.iter().find(|c| uid.split(':').nth(1) == Some(c.0)).unwrap();
        let suffix = if hidden { " (mixer)" } else { "" };
        assert_eq!(string(id, kAudioObjectPropertyName), format!("{}{suffix}", cable.1));
        assert_eq!(value::<u32>(id, kAudioDevicePropertyIsHidden), hidden as u32, "{uid}");
        for (scope, ours) in [(INPUT, input), (OUTPUT, !input)] {
            let streams: Vec<u32> = values(id, kAudioDevicePropertyStreams, scope);
            assert_eq!(streams.len(), ours as usize, "{uid}");
            let default: Vec<u32> = values(id, kAudioDevicePropertyDeviceCanBeDefaultDevice, scope);
            assert_eq!(default, [(ours && !hidden) as u32], "{uid}");
        }
        let streams: Vec<u32> = values(id, kAudioDevicePropertyStreams, GLOBAL);
        let stream = streams[0];
        assert_eq!(value::<u32>(stream, kAudioObjectPropertyOwner), id);
        assert_eq!(value::<u32>(stream, kAudioStreamPropertyDirection), input as u32);
        let format: AudioStreamBasicDescription = value(stream, kAudioStreamPropertyVirtualFormat);
        assert_eq!((format.mSampleRate, format.mChannelsPerFrame, format.mBytesPerFrame), (RATE, 2, 8));
        for selector in [
            kAudioObjectPropertyBaseClass,
            kAudioObjectPropertyClass,
            kAudioObjectPropertyOwner,
            kAudioObjectPropertyOwnedObjects,
            kAudioObjectPropertyControlList,
            kAudioObjectPropertyManufacturer,
            kAudioDevicePropertyModelUID,
            kAudioDevicePropertyTransportType,
            kAudioDevicePropertyRelatedDevices,
            kAudioDevicePropertyClockDomain,
            kAudioDevicePropertyDeviceIsAlive,
            kAudioDevicePropertyDeviceIsRunning,
            kAudioDevicePropertyDeviceCanBeDefaultSystemDevice,
            kAudioDevicePropertyLatency,
            kAudioDevicePropertySafetyOffset,
            kAudioDevicePropertyNominalSampleRate,
            kAudioDevicePropertyAvailableNominalSampleRates,
            kAudioDevicePropertyPreferredChannelsForStereo,
            kAudioDevicePropertyPreferredChannelLayout,
            kAudioDevicePropertyZeroTimeStampPeriod,
        ] {
            read(id, selector, GLOBAL).unwrap_or_else(|e| panic!("{selector:#x} of {uid}: {e:#x}"));
        }
        for selector in [
            kAudioObjectPropertyBaseClass,
            kAudioObjectPropertyClass,
            kAudioStreamPropertyIsActive,
            kAudioStreamPropertyTerminalType,
            kAudioStreamPropertyStartingChannel,
            kAudioDevicePropertyLatency,
            kAudioStreamPropertyPhysicalFormat,
            kAudioStreamPropertyAvailableVirtualFormats,
            kAudioStreamPropertyAvailablePhysicalFormats,
        ] {
            read(stream, selector, GLOBAL).unwrap_or_else(|e| panic!("{selector:#x} of {uid}'s stream: {e:#x}"));
        }
        uids.push(uid);
    }
    uids.sort();
    uids.dedup();
    assert_eq!(uids.len(), CABLES.len() * 2);
    assert_eq!(device("something else"), kAudioObjectUnknown);
}

#[test]
fn only_the_one_format_can_be_set() {
    let _lease = lease();
    let (d, i) = driver();
    let id = device("busmix:b1");
    let set = |rate: f64, size: u32| unsafe {
        let a = address(kAudioDevicePropertyNominalSampleRate, GLOBAL);
        (i.set_property_data)(d, id, 0, &a, 0, null(), size, (&raw const rate).cast())
    };
    assert_eq!(set(RATE, 8), 0);
    assert_ne!(set(44_100.0, 8), 0);
    assert_eq!(set(RATE, 4), kAudioHardwareBadPropertySizeError);
    let a = address(kAudioObjectPropertyName, GLOBAL);
    assert_ne!(unsafe { (i.set_property_data)(d, id, 0, &a, 0, null(), 8, null()) }, 0);
}

#[test]
fn bad_calls_are_refused() {
    let _lease = lease();
    let (d, i) = driver();
    let mut unknown: Driver = d;
    unsafe {
        assert_ne!((i.query_interface)(d, InterfaceId([7; 16]), &mut unknown), 0);
        assert!(unknown.is_null());
        assert!(busmix_driver_factory(null(), uuid([7; 16])).is_null());
        let name = address(kAudioObjectPropertyName, GLOBAL);
        for id in [0, 2, 3, 4, 5, 100_000, u32::MAX] {
            assert_eq!((i.has_property)(d, id, 0, &name), 0);
            assert_eq!(read(id, kAudioObjectPropertyName, GLOBAL), Err(kAudioHardwareBadObjectError));
            assert_eq!((i.start_io)(d, id, 0), kAudioHardwareBadObjectError);
            let (mut s, mut h, mut n) = (0.0, 0, 0);
            assert_eq!((i.get_zero_time_stamp)(d, id, 0, &mut s, &mut h, &mut n), kAudioHardwareBadObjectError);
            assert_ne!((i.do_io_operation)(d, id, id.wrapping_add(1), 0, READ, 8, null(), null_mut(), null_mut()), 0);
        }
        let id = device("busmix:b1");
        assert_eq!(read(id, 0x1234_5678, GLOBAL), Err(kAudioHardwareUnknownPropertyError));
        let (mut used, mut small) = (0, 0u32);
        let e = (i.get_property_data)(d, id, 0, &name, 0, null(), 4, &mut used, (&raw mut small).cast());
        assert_eq!((e, small), (kAudioHardwareBadPropertySizeError, 0));
        assert_ne!((i.get_property_data)(d, id, 0, null(), 0, null(), 4, &mut used, (&raw mut small).cast()), 0);
        // lists are cut to what fits
        let mut two = [0u32; 2];
        let list = address(kAudioPlugInPropertyDeviceList, GLOBAL);
        assert_eq!((i.get_property_data)(d, 1, 0, &list, 0, null(), 9, &mut used, two.as_mut_ptr().cast()), 0);
        assert_eq!(used, 8);
        assert_eq!(two, [device("busmix:b1"), device("busmix:b1:mixer")]);
    }
}

#[test]
fn the_clock_runs_at_48_khz() {
    let _lease = lease();
    let (d, i) = driver();
    let stamp = |id| unsafe {
        let (mut sample, mut host, mut seed) = (0.0, 0, 0);
        assert_eq!((i.get_zero_time_stamp)(d, id, 0, &mut sample, &mut host, &mut seed), 0);
        (sample, host, seed)
    };
    let (a, b) = (device("busmix:b1"), device("busmix:in2:mixer"));
    let first = stamp(a);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let last = stamp(a);
    assert!(last.1 <= unsafe { mach_absolute_time() });
    assert_eq!(last, stamp(b), "one clock for all");
    let frames = last.0 - first.0;
    assert_eq!(frames % value::<u32>(a, kAudioDevicePropertyZeroTimeStampPeriod) as f64, 0.0);
    // 24 MHz on Apple Silicon, 1 GHz on Intel
    let ticks = if cfg!(target_arch = "aarch64") { 24e6 } else { 1e9 };
    let rate = frames / ((last.1 - first.1) as f64 / ticks);
    assert!(frames > 0.0 && (rate - RATE).abs() < 0.01, "{rate} Hz");
}

/// One IO operation at a sample time.
fn io(id: u32, operation: u32, time: f64, audio: &mut [[f32; 2]]) -> i32 {
    wide_io(id, operation, time, 1, audio)
}
fn wide_io(id: u32, operation: u32, time: f64, pairs: u32, audio: &mut [[f32; 2]]) -> i32 {
    let (d, i) = driver();
    let mut cycle: CycleInfo = unsafe { std::mem::zeroed() };
    cycle.input.mSampleTime = time;
    cycle.output.mSampleTime = time;
    let (mut will, mut in_place) = (0, 0);
    let n = audio.len() as u32 / pairs;
    unsafe {
        assert_eq!((i.will_do_io_operation)(d, id, 0, operation, &mut will, &mut in_place), 0);
        assert_eq!((i.begin_io_operation)(d, id, 0, operation, n, &cycle), 0);
        let e = (i.do_io_operation)(d, id, id + 1, 0, operation, n, &cycle, audio.as_mut_ptr().cast(), null_mut());
        assert_eq!((i.end_io_operation)(d, id, 0, operation, n, &cycle), 0);
        assert_eq!(e == 0, will == 1, "says it will do {operation:#x}: {will}, but returns {e:#x}");
        e
    }
}

#[test]
fn audio_passes_through_every_cable_in_one_direction() {
    let _lease = lease();
    for (n, (id, _, microphone)) in CABLES.into_iter().enumerate() {
        let (theirs, ours) = (device(&format!("busmix:{id}")), device(&format!("busmix:{id}:mixer")));
        let (from, to) = if microphone { (ours, theirs) } else { (theirs, ours) };
        let mut wrong = [[0.0; 2]; 8];
        assert_ne!(io(from, READ, 0.0, &mut wrong), 0);
        assert_ne!(io(to, WRITE, 0.0, &mut wrong), 0);
        let sample = |t: usize| [(t + n * 7) as f32, -(t as f32)];
        // different block sizes, for longer than the buffer holds
        let (mut written, mut heard) = (0, 0);
        while heard < 60_000 {
            while written < heard + 1024 {
                let mut block: Vec<_> = (written..written + 480).map(sample).collect();
                assert_eq!(io(from, WRITE, 1e6 + written as f64, &mut block), 0);
                written += 480;
            }
            let mut block = [[9.0; 2]; 512];
            assert_eq!(io(to, READ, 1e6 + heard as f64, &mut block), 0);
            assert!(block.iter().enumerate().all(|(i, f)| *f == sample(heard + i)), "{} at {heard}", id);
            heard += 512;
        }
        // nobody writes any more: silence, not the old audio again
        let mut block = [[9.0; 2]; 512];
        io(to, READ, 1e6 + (written + 16_384) as f64, &mut block);
        assert!(block.iter().all(|f| *f == [0.0; 2]), "{} repeats itself", id);
        // the writer returns much later: only what it writes now
        io(from, WRITE, 2e6, &mut [[0.5; 2]; 256]);
        io(to, READ, 2e6 - 256.0, &mut block);
        assert!(block[..256].iter().all(|f| *f == [0.0; 2]) && block[256..].iter().all(|f| *f == [0.5; 2]));
        // a short gap is silent
        io(from, WRITE, 2e6 + 300.0, &mut [[0.25; 2]; 212]);
        io(to, READ, 2e6, &mut block);
        assert_eq!([block[255], block[256], block[299], block[300]], [[0.5; 2], [0.0; 2], [0.0; 2], [0.25; 2]]);
    }
}

#[test]
fn wide_cables_keep_every_channel() {
    let _lease = lease();
    let told_before = device("busmix:b1");
    let text = "mic\tb1\tCall mic\t8\nmic\tb2\tRecording\nout\tin1\tMusic\t6\nout\tin2\tQuad\t4\n";
    assert_eq!(set_text(text), 0);
    assert_eq!(string(1, LIST), text);
    assert_ne!(device("busmix:b1"), told_before, "applications must see that it's another device");
    for (id, microphone, pairs) in [("b1", true, 4), ("b2", true, 1), ("in1", false, 3), ("in2", false, 2)] {
        let (theirs, ours) = (device(&format!("busmix:{id}")), device(&format!("busmix:{id}:mixer")));
        for id in [theirs, ours] {
            let format: AudioStreamBasicDescription = value(id + 1, kAudioStreamPropertyVirtualFormat);
            assert_eq!((format.mChannelsPerFrame, format.mBytesPerFrame), (2 * pairs, 8 * pairs));
            let layout = read(id, kAudioDevicePropertyPreferredChannelLayout, GLOBAL).unwrap();
            let words: Vec<u32> = layout.as_chunks().0.iter().map(|w| u32::from_ne_bytes(*w)).collect();
            assert_eq!((words[2], words.len() as u32), (2 * pairs, 3 + 5 * 2 * pairs));
            assert_eq!(value::<[u32; 2]>(id, kAudioDevicePropertyPreferredChannelsForStereo), [1, 2]);
        }
        let (from, to) = if microphone { (ours, theirs) } else { (theirs, ours) };
        let sample = |t: usize| (0..pairs as usize).map(move |p| [(t * 8 + 2 * p) as f32, (t * 8 + 2 * p + 1) as f32]);
        for start in (0..40_000).step_by(480) {
            let mut block: Vec<_> = (start..start + 480).flat_map(sample).collect();
            assert_eq!(wide_io(from, WRITE, 3e6 + start as f64, pairs, &mut block), 0);
            // a little behind it, so that both cross the end of the buffer at different times
            let Some(behind) = start.checked_sub(100) else { continue };
            let mut heard = vec![[9.0; 2]; 480 * pairs as usize];
            assert_eq!(wide_io(to, READ, 3e6 + behind as f64, pairs, &mut heard), 0);
            assert!(heard.into_iter().eq((behind..behind + 480).flat_map(sample)), "{id} at {behind}");
        }
    }
    for bad in ["mic\tb1\tx\t3\n", "mic\tb1\tx\t2\n", "mic\tb1\tx\t10\n", "mic\tb1\tx\t\n", "mic\tb1\tx\t4\t4\n"] {
        assert_ne!(set_text(bad), 0, "{bad:?}");
        assert_eq!(string(1, LIST), text);
    }
}

#[test]
fn a_device_runs_while_anyone_uses_it() {
    let _lease = lease();
    let (d, i) = driver();
    let id = device("busmix:in2");
    let running = || value::<u32>(id, kAudioDevicePropertyDeviceIsRunning);
    assert_eq!(running(), 0);
    (i.start_io)(d, id, 1);
    (i.start_io)(d, id, 2);
    (i.stop_io)(d, id, 1);
    assert_eq!(running(), 1);
    (i.stop_io)(d, id, 2);
    (i.stop_io)(d, id, 2);
    assert_eq!(running(), 0);
}

#[test]
fn all_devices_change_their_rate_and_stay() {
    let _lease = lease();
    let (d, i) = driver();
    let ids = || -> Vec<u32> { values(1, kAudioPlugInPropertyDeviceList, GLOBAL) };
    let rate = |id| value::<f64>(id, kAudioDevicePropertyNominalSampleRate);
    let seed = |id| unsafe {
        let (mut sample, mut host, mut seed) = (0.0, 0, 0);
        assert_eq!((i.get_zero_time_stamp)(d, id, 0, &mut sample, &mut host, &mut seed), 0);
        seed
    };
    let asked = |count: usize| {
        let started = Instant::now();
        while ASKED.lock().unwrap().len() < count {
            assert!(started.elapsed() < Duration::from_secs(5), "{:?}", ASKED.lock().unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        std::mem::take(&mut *ASKED.lock().unwrap())
    };
    let before = ids();
    ASKED.lock().unwrap().clear();
    let (mic, mixer) = (device("busmix:b1"), device("busmix:b1:mixer"));
    let old = seed(mic);
    for (new, line) in [(96_000.0, "rate\t96000\n"), (44_100.0, "rate\t44100\n"), (RATE, "")] {
        let text = format!("{line}{}", text_of(&CABLES));
        let was = rate(mic);
        assert_eq!(set_text(&text), 0);
        assert_eq!(string(1, LIST), text);
        stored(&text);
        let mut all = asked(before.len());
        assert!(before.iter().all(|id| rate(*id) == was), "not before Core Audio is ready");
        // one side first: nothing gets through, and nothing breaks
        all.sort_by_key(|(id, _)| *id != mixer);
        for (n, (id, action)) in all.iter().enumerate() {
            assert_eq!((i.perform_configuration_change)(d, *id, *action, null_mut()), 0);
            if n == 0 {
                assert_eq!((rate(mixer), rate(mic)), (new, was));
            }
        }
        assert_eq!(ids(), before, "applications would lose their devices");
        for id in &before {
            assert_eq!(rate(*id), new);
            let format: AudioStreamBasicDescription = value(*id + 1, kAudioStreamPropertyVirtualFormat);
            assert_eq!(format.mSampleRate, new);
            let range: AudioValueRange = value(*id, kAudioDevicePropertyAvailableNominalSampleRates);
            assert_eq!((range.mMinimum, range.mMaximum), (new, new));
        }
        assert_eq!(seed(mic) == old, new == RATE, "the clock counts differently");
        // audio passes as before
        assert_eq!(io(mixer, WRITE, 5e6 + new, &mut [[0.5; 2]; 64]), 0);
        let mut heard = [[0.0; 2]; 64];
        assert_eq!(io(mic, READ, 5e6 + new, &mut heard), 0);
        assert_eq!(heard, [[0.5; 2]; 64]);
    }
    // a new one has the rate at once, and nobody is asked for it
    assert_eq!(set_text("rate\t96000\nmic\tfast\tFast\n"), 0);
    assert_eq!(rate(device("busmix:fast")), 96_000.0);
    stored("rate\t96000\nmic\tfast\tFast\n");
    assert_eq!(*ASKED.lock().unwrap(), []);
    let gone = (i.perform_configuration_change)(d, mic, 96_000, null_mut());
    assert_eq!(gone, kAudioHardwareBadObjectError);
}

fn told(what: &str, ready: impl Fn(&[(u32, u32)]) -> bool) -> Vec<(u32, u32)> {
    let started = Instant::now();
    loop {
        let told = TOLD.lock().unwrap().clone();
        if ready(&told) {
            return told;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "{what}: {told:x?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn stored(text: &str) {
    let started = Instant::now();
    while *STORED.lock().unwrap() != text {
        assert!(started.elapsed() < Duration::from_secs(5), "not stored: {text:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn cables_come_go_and_change_names_while_others_run() {
    let _lease = lease();
    // wait for what earlier tests caused
    let marker = [("marker", "x", true)];
    assert_eq!(set_text(&text_of(&marker)), 0);
    stored(&text_of(&marker));
    assert_eq!(set_text(&text_of(&CABLES)), 0);
    stored(&text_of(&CABLES));
    assert_eq!(string(1, LIST), text_of(&CABLES));
    let ids = || -> Vec<u32> { values(1, kAudioPlugInPropertyDeviceList, GLOBAL) };
    let (before, b1) = (ids(), device("busmix:b1"));
    let (d, i) = driver();
    (i.start_io)(d, b1, 1);

    // another name: the same device, and everyone hears of it
    TOLD.lock().unwrap().clear();
    let mut cables = CABLES;
    cables[0].1 = "Team calls";
    assert_eq!(set_text(&text_of(&cables)), 0);
    assert_eq!((ids(), device("busmix:b1")), (before.clone(), b1));
    assert_eq!(string(b1, kAudioObjectPropertyName), "Team calls");
    let all = told("the name", |t| t.contains(&(b1, kAudioObjectPropertyName)) && t.contains(&(1, LIST)));
    assert!(!all.contains(&(1, kAudioPlugInPropertyDeviceList)), "the list is the same");
    assert!(all.contains(&(b1 + 3, kAudioObjectPropertyName)), "the mixer's side too");
    stored(&text_of(&cables));

    // one goes, one comes
    TOLD.lock().unwrap().clear();
    let gone = device("busmix:b2");
    cables[1] = ("new", "Stream", true);
    assert_eq!(set_text(&text_of(&cables)), 0);
    told("the devices", |t| t.contains(&(1, kAudioPlugInPropertyDeviceList)));
    assert_eq!(device("busmix:b2"), kAudioObjectUnknown);
    assert_eq!(read(gone, kAudioObjectPropertyName, GLOBAL), Err(kAudioHardwareBadObjectError));
    assert_eq!((i.stop_io)(d, gone, 1), kAudioHardwareBadObjectError);
    let new = device("busmix:new");
    assert!(new != kAudioObjectUnknown && !before.contains(&new), "IDs are never used again");
    assert_eq!(device("busmix:b1"), b1);
    assert_eq!(value::<u32>(b1, kAudioDevicePropertyDeviceIsRunning), 1);
    (i.stop_io)(d, b1, 1);

    // the same ID as an output is another device
    cables[1].2 = false;
    assert_eq!(set_text(&text_of(&cables)), 0);
    let other = device("busmix:new");
    assert_ne!(other, new);
    assert_eq!(values::<u32>(other, kAudioDevicePropertyStreams, OUTPUT).len(), 1);

    // many times over, more than there are places
    for n in 0..300 {
        let id = format!("n{n}");
        assert_eq!(set_text(&text_of(&[CABLES[0], (&id, "x", false)])), 0);
        assert_ne!(device(&format!("busmix:{id}")), kAudioObjectUnknown);
        assert_eq!((ids().len(), device("busmix:b1")), (4, b1));
    }
    let many: Vec<String> = (0..MAX).map(|n| format!("m{n}")).collect();
    let many: Vec<_> = many.iter().map(|id| (id.as_str(), "x", true)).collect();
    assert_eq!(set_text(&text_of(&many)), 0);
    assert_eq!(ids().len(), 2 * MAX);
    assert_eq!(set_text(""), 0);
    assert!(ids().is_empty());
}

/// What a client hears of one frame that each of some cables plays.
fn hears(id: u32, client: u32) -> [f32; 2] {
    let (d, i) = driver();
    let mut cycle: CycleInfo = unsafe { std::mem::zeroed() };
    cycle.input.mSampleTime = 7e6;
    let mut audio = [[9.0f32; 2]; 64];
    let out = audio.as_mut_ptr().cast();
    assert_eq!(unsafe { (i.do_io_operation)(d, id, id + 1, client, READ, 64, &cycle, out, null_mut()) }, 0);
    assert!(audio.iter().all(|f| *f == audio[0]));
    audio[0]
}

#[test]
fn a_shared_microphone_gives_each_application_its_own() {
    let _lease = lease();
    let (d, i) = driver();
    let me = 4321;
    let shared = |gives: &str| {
        format!("mic\tb1\tCall mic\nown\tb2\tRecording\t8\nout\tin1\tMusic\napp\tapps\tBusmix Microphone{gives}\n")
    };
    let first = shared("\tcom.example.Calls=b1\tcom.example.browser=b2");
    assert_eq!(set_text_as(me, &first), 0);
    assert_eq!(string(1, LIST), first);
    // it's nothing for after a restart
    stored("mic\tb1\tCall mic\nown\tb2\tRecording\t8\nout\tin1\tMusic\n");
    let [b1, b2, apps] = ["b1", "b2", "apps"].map(|id| device(&format!("busmix:{id}")));
    let can = |id| values::<u32>(id, kAudioDevicePropertyDeviceCanBeDefaultDevice, INPUT);
    assert_eq!([can(b1), can(b2), can(apps)], [[1], [0], [1]]);
    assert_eq!([b1, b2, apps].map(|id| value::<u32>(id, kAudioDevicePropertyIsHidden)), [0, 1, 0]);
    // each client asks for itself only if the format says so
    let flags = |id: u32| value::<AudioStreamBasicDescription>(id + 1, kAudioStreamPropertyVirtualFormat).mFormatFlags;
    assert_eq!([b1, b2, apps].map(|id| flags(id) & kAudioFormatFlagIsNonMixable != 0), [false, false, true]);

    let client = |id: u32, process: i32, name: Option<&str>, come: bool| {
        let bundle = name.map(CFString::from_str);
        let bundle = bundle.as_ref().map_or(null(), |b| &raw const **b);
        let info = ClientInfo { id, process, native_endian: 1, bundle };
        let what = if come { i.add_device_client } else { i.remove_device_client };
        // Core Audio says it for every device
        let all: Vec<u32> = values(1, kAudioPlugInPropertyDeviceList, GLOBAL);
        for id in all {
            let e = unsafe { what(d, id, &info) };
            // the shared one may go while it's being said
            assert!(e == 0 || !come, "{e:#x}");
        }
    };
    client(1, 100, Some("com.example.calls"), true);
    client(2, 101, Some("com.example.browser.helper.Renderer"), true);
    client(3, 102, Some("com.example.browserish"), true);
    client(4, 103, None, true);
    client(5, me, Some("dev.busmix.app"), true);
    let play = || {
        for (id, pairs, sound) in [("b1", 1, 0.1), ("b2", 4, 0.2), ("apps", 1, 0.5)] {
            let mut block = vec![[9.0; 2]; 64 * pairs as usize];
            block.iter_mut().step_by(pairs as usize).for_each(|f| *f = [sound, -sound]);
            assert_eq!(wide_io(device(&format!("busmix:{id}:mixer")), WRITE, 7e6, pairs, &mut block), 0);
        }
    };
    play();
    let all = || [1, 2, 3, 4, 99].map(|c| hears(apps, c)[0]);
    assert_eq!(all(), [0.1, 0.2, 0.5, 0.5, 0.0], "one that nobody announced hears nothing");
    assert_eq!(hears(apps, 2), [0.2, -0.2], "the first two channels");

    // other choices, while they record
    assert_eq!(set_text_as(me, &shared("\tpid:103=b2\t*=b1")), 0);
    assert_eq!(device("busmix:apps"), apps, "nobody may lose it");
    assert_eq!(all(), [0.1, 0.1, 0.1, 0.2, 0.0]);
    assert_eq!(set_text_as(me, &shared("\tcom.example.calls=gone")), 0);
    assert_eq!(all(), [0.0, 0.5, 0.5, 0.5, 0.0], "never another one's");
    client(3, 102, Some("com.example.browserish"), false);
    assert_eq!(all(), [0.0, 0.5, 0.0, 0.5, 0.0]);

    // very many come and go
    for n in 0..5000 {
        client(1000 + n, 7, Some("x"), true);
        assert_eq!(hears(apps, 1000 + n)[0], 0.5);
        client(1000 + n, 7, Some("x"), false);
    }

    // it goes with the program that wanted it, and the others stay
    assert_eq!(set_text_as(me, &first), 0);
    client(5, me, Some("dev.busmix.app"), false);
    assert_eq!(device("busmix:apps"), kAudioObjectUnknown);
    assert_eq!((device("busmix:b1"), device("busmix:b2")), (b1, b2));

    for bad in ["\tnothing", "\t=b1", "\ta=b 1", "\n app\ttwo\tTwo", "\napp\ttwo\tTwo"] {
        assert_ne!(set_text(&shared(bad)), 0, "{bad:?}");
    }
}

#[test]
fn the_shared_microphone_can_be_the_default() {
    let _lease = lease();
    assert_eq!(set_text(&format!("{}app\tall\tAll\tone=b1\n", text_of(&CABLES))), 0);
    let all = device("busmix:all");
    let ask = |object: u32, selector: u32, scope: u32, process: libc::pid_t| {
        let (d, i) = driver();
        let (a, mut data, mut used) = (address(selector, scope), [0u8; 256], 0);
        let e = unsafe {
            (i.get_property_data)(d, object, process, &a, 0, null(), 256, &mut used, data.as_mut_ptr().cast())
        };
        assert_eq!(e, 0);
        data
    };
    let apart = |process: libc::pid_t| {
        let data = ask(all + 1, kAudioStreamPropertyPhysicalFormat, GLOBAL, process);
        let format = unsafe { data.as_ptr().cast::<AudioStreamBasicDescription>().read_unaligned() };
        format.mFormatFlags & kAudioFormatFlagIsNonMixable != 0
    };
    let look = |process| ask(all, kAudioDevicePropertyDeviceCanBeDefaultDevice, INPUT, process);
    assert!(apart(0) && apart(7));
    // only right after that question, once, and only for Core Audio itself
    look(0);
    assert!(!apart(0) && apart(0));
    look(0);
    assert!(apart(7) && !apart(0));
    look(7);
    assert!(apart(0));
    // it sets a device up after other questions
    look(0);
    ask(all, kAudioDevicePropertySafetyOffset, INPUT, 0);
    assert!(apart(0));
    look(0);
    ask(all + 1, kAudioStreamPropertyStartingChannel, GLOBAL, 0);
    assert!(apart(0));
    // which come on any thread, between those about other devices
    look(0);
    std::thread::scope(|s| {
        s.spawn(|| {
            ask(device("busmix:b1") + 1, kAudioStreamPropertyPhysicalFormat, GLOBAL, 0);
            assert!(!apart(0));
        });
    });
    assert_eq!(set_text(&text_of(&CABLES)), 0);
}

#[test]
fn bad_lists_change_nothing() {
    let _lease = lease();
    let long = "x".repeat(65);
    let many: String = (0..=MAX).map(|n| format!("mic\tm{n}\tx\n")).collect();
    for bad in [
        "mic",
        "mic\ta",
        "mic\ta\t",
        "rate\t",
        "rate\t12345\nmic\ta\tName",
        "rate\t48000Hz\n",
        "mic\ta\tName\nrate\t96000",
        "mic\t\tName",
        "mic\ta\tName\tmore",
        "speaker\ta\tName",
        "mic\ta:mixer\tName",
        "mic\ta b\tName",
        "mic\ta\tNa\u{7}me",
        "mic\ta\tOne\nout\ta\tTwo",
        "mic\ta\tName\n\nmic\tb\tName",
        &format!("mic\ta\t{long}"),
        &format!("mic\t{long}\tName"),
        &many,
        &"\0".repeat(1_000_000),
    ] {
        assert_ne!(set_text(bad), 0, "{:?}", &bad[..bad.len().min(40)]);
        assert_eq!(string(1, LIST), text_of(&CABLES));
    }
    let (d, i) = driver();
    let a = address(LIST, GLOBAL);
    let nothing: *const CFString = null();
    unsafe {
        assert_ne!((i.set_property_data)(d, 1, 0, &a, 0, null(), 8, null()), 0);
        assert_ne!((i.set_property_data)(d, 1, 0, &a, 0, null(), 4, (&raw const nothing).cast()), 0);
        assert_ne!((i.set_property_data)(d, 1, 0, &a, 0, null(), 8, (&raw const nothing).cast()), 0);
        // only the plug-in has the list
        assert_ne!((i.set_property_data)(d, device("busmix:b1"), 0, &a, 0, null(), 8, null()), 0);
        let mut can = 0;
        assert_eq!((i.is_property_settable)(d, 1, 0, &a, &mut can), 0);
        assert_eq!(can, 1);
    }
    let info: Vec<[u32; 3]> = values(1, kAudioObjectPropertyCustomPropertyInfoList, GLOBAL);
    assert_eq!(info, [[LIST, u32::from_be_bytes(*b"cfst"), 0]]);
}

/// Audio and questions on some threads while another keeps changing the cables.
#[test]
fn changes_during_audio_are_safe() {
    let _lease = lease();
    let until = Instant::now() + Duration::from_secs(2);
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                let (d, i) = driver();
                let mut time = 0.0;
                while Instant::now() < until {
                    let mut ids = [0u32; 2 * MAX];
                    let (a, mut used) = (address(kAudioPlugInPropertyDeviceList, GLOBAL), 0);
                    let size = size_of_val(&ids) as u32;
                    unsafe { (i.get_property_data)(d, 1, 0, &a, 0, null(), size, &mut used, ids.as_mut_ptr().cast()) };
                    for id in ids.into_iter().filter(|id| *id != 0) {
                        // any of these may be gone by now
                        let mut block = [[0.5f32; 2]; 64];
                        let mut cycle: CycleInfo = unsafe { std::mem::zeroed() };
                        cycle.input.mSampleTime = time;
                        cycle.output.mSampleTime = time;
                        for operation in [READ, WRITE] {
                            let block = block.as_mut_ptr().cast();
                            unsafe { (i.do_io_operation)(d, id, id + 1, 0, operation, 64, &cycle, block, null_mut()) };
                        }
                        let (name, mut text) = (address(kAudioObjectPropertyName, GLOBAL), null_mut::<CFString>());
                        let out = (&raw mut text).cast();
                        let e = unsafe { (i.get_property_data)(d, id, 0, &name, 0, null(), 8, &mut used, out) };
                        assert_eq!(e == 0, !text.is_null());
                        drop(NonNull::new(text).map(|t| unsafe { CFRetained::from_raw(t) }));
                    }
                    time += 64.0;
                }
            });
        }
        let mut n = 0;
        while Instant::now() < until {
            n += 1;
            let (id, name) = (format!("n{}", n % 7), format!("Name {n}"));
            assert_eq!(set_text(&text_of(&[CABLES[0], (&id, &name, n % 2 == 0), ("b2", &name, true)])), 0);
        }
        assert!(n > 100, "{n} changes");
    });
}

#[test]
fn an_output_can_have_a_volume() {
    let _lease = lease();
    let (d, i) = driver();
    let list = |word: &str| format!("mic\tb1\tCall mic\n{word}\tin1\tMusic\t4\n");
    assert_eq!(set_text_as(4321, &list("out")), 0);
    let music = device("busmix:in1");
    let controls = |id: u32| values::<u32>(id, kAudioObjectPropertyControlList, GLOBAL);
    assert!(controls(music).is_empty());
    // the device stays as it gets one
    assert_eq!(set_text_as(4321, &list("vol")), 0);
    assert_eq!((device("busmix:in1"), string(1, LIST)), (music, list("vol")));
    told("the controls", |t| t.contains(&(music, kAudioObjectPropertyControlList)));
    stored(&list("out"));
    let all = controls(music);
    let [volume, mute] = all[..] else { panic!("{all:?}") };
    assert!(controls(device("busmix:in1:mixer")).is_empty() && controls(device("busmix:b1")).is_empty());
    assert_eq!(values::<u32>(music, kAudioObjectPropertyOwnedObjects, OUTPUT), [music + 1, volume, mute]);
    assert_eq!(value::<u32>(volume, kAudioObjectPropertyClass), kAudioVolumeControlClassID);
    assert_eq!(value::<u32>(mute, kAudioObjectPropertyClass), kAudioMuteControlClassID);
    for id in [volume, mute] {
        assert_eq!(value::<u32>(id, kAudioObjectPropertyOwner), music);
        assert_eq!(value::<u32>(id, kAudioControlPropertyScope), OUTPUT);
        assert_eq!(value::<u32>(id, kAudioControlPropertyElement), 0);
    }

    let set = |id: u32, selector: u32, to: [u8; 4]| {
        let (a, mut can) = (address(selector, GLOBAL), 0);
        assert_eq!(unsafe { (i.is_property_settable)(d, id, 0, &a, &mut can) }, 0);
        assert_eq!(can, 1);
        assert_eq!(unsafe { (i.set_property_data)(d, id, 0, &a, 0, null(), 4, to.as_ptr().cast()) }, 0);
    };
    let [scalar, db] = [kAudioLevelControlPropertyScalarValue, kAudioLevelControlPropertyDecibelValue];
    let now = || (value::<f32>(volume, scalar), value::<f32>(volume, db));
    let range: AudioValueRange = value(volume, kAudioLevelControlPropertyDecibelRange);
    assert_eq!((range.mMinimum, range.mMaximum, now()), (-60.0, 0.0, (1.0, 0.0)));
    let clear = || TOLD.lock().unwrap().clear();
    clear();
    set(volume, scalar, 0.25f32.to_ne_bytes());
    assert_eq!(now(), (0.25, -30.0));
    told("the volume", |t| t.contains(&(volume, scalar)) && t.contains(&(volume, db)));
    for (to, is) in [(-60.0, (0.0, -60.0)), (-99.0, (0.0, -60.0)), (7.0, (1.0, 0.0)), (f32::NAN, (0.0, -60.0))] {
        set(volume, db, f32::to_ne_bytes(to));
        assert_eq!(now(), is);
    }
    set(mute, kAudioBooleanControlPropertyValue, 1u32.to_ne_bytes());
    assert_eq!(value::<u32>(mute, kAudioBooleanControlPropertyValue), 1);
    told("the mute", |t| t.contains(&(mute, kAudioBooleanControlPropertyValue)));
    let convert = |selector: u32, from: f32| {
        let (a, mut x, mut used) = (address(selector, GLOBAL), from, 0);
        let e = unsafe { (i.get_property_data)(d, volume, 0, &a, 0, null(), 4, &mut used, (&raw mut x).cast()) };
        assert_eq!((e, used), (0, 4));
        x
    };
    assert_eq!(convert(kAudioLevelControlPropertyConvertScalarToDecibels, 0.25), -30.0);
    assert_eq!(convert(kAudioLevelControlPropertyConvertDecibelsToScalar, -30.0), 0.25);

    // what's played isn't changed here
    let mut block = vec![[0.5; 2]; 64 * 2];
    assert_eq!(wide_io(music, WRITE, 7e6, 2, &mut block), 0);
    let mut heard = vec![[9.0; 2]; 64 * 2];
    assert_eq!(wide_io(device("busmix:in1:mixer"), READ, 7e6, 2, &mut heard), 0);
    assert_eq!(heard, block);

    // it can lose it, and goes with the program that wanted it
    assert_eq!(set_text_as(4321, &list("out")), 0);
    assert_eq!(device("busmix:in1"), music);
    assert_eq!(read(volume, scalar, GLOBAL), Err(kAudioHardwareBadObjectError));
    assert_eq!(set_text_as(4321, &list("vol")), 0);
    let info = ClientInfo { id: 5, process: 4321, native_endian: 1, bundle: null() };
    assert_eq!(unsafe { (i.add_device_client)(d, music, &info) }, 0);
    assert_eq!(unsafe { (i.remove_device_client)(d, music, &info) }, 0);
    assert_eq!(string(1, LIST), "mic\tb1\tCall mic\n");
}

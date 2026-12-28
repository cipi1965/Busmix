//! Plays the part of Core Audio: makes the calls it would make, and some it shouldn't.
//!
//! Set `BUSMIX_BUNDLE` to a built Busmix.driver to load that as a plug-in, the way macOS does, instead of the crate.
#![cfg(target_os = "macos")]

use busmix_mac_driver::abi::*;
use busmix_mac_driver::{CABLES, RATE};
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::{CFRetained, CFString};
use std::ffi::c_void;
use std::ptr::{NonNull, null, null_mut};
use std::sync::OnceLock;

type Driver = *const *const Interface;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFUUIDCreateFromUUIDBytes(allocator: *const c_void, bytes: InterfaceId) -> *const c_void;
    fn CFURLCreateFromFileSystemRepresentation(
        a: *const c_void,
        path: *const u8,
        len: isize,
        dir: u8,
    ) -> *const c_void;
    fn CFPlugInCreate(allocator: *const c_void, url: *const c_void) -> *const c_void;
    fn CFPlugInFindFactoriesForPlugInTypeInPlugIn(
        kind: *const c_void,
        plug_in: *const c_void,
    ) -> *const c_void;
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFPlugInInstanceCreate(
        a: *const c_void,
        factory: *const c_void,
        kind: *const c_void,
    ) -> *const c_void;
    fn mach_absolute_time() -> u64;
}

fn uuid(bytes: Uuid) -> *const c_void {
    unsafe { CFUUIDCreateFromUUIDBytes(null(), InterfaceId(bytes)) }
}

/// The plug-in, initialised once like in Core Audio.
fn plug_in() -> (Driver, &'static Interface) {
    static DRIVER: OnceLock<usize> = OnceLock::new();
    let driver = *DRIVER.get_or_init(|| unsafe {
        let kind = uuid(TYPE_ID);
        let unknown = match std::env::var("BUSMIX_BUNDLE") {
            Ok(path) => {
                let url = CFURLCreateFromFileSystemRepresentation(
                    null(),
                    path.as_ptr(),
                    path.len() as isize,
                    1,
                );
                let bundle = CFPlugInCreate(null(), url);
                assert!(!bundle.is_null(), "{path} is not a plug-in");
                let factories = CFPlugInFindFactoriesForPlugInTypeInPlugIn(kind, bundle);
                assert_eq!(
                    CFArrayGetCount(factories),
                    1,
                    "factories for the audio server type"
                );
                CFPlugInInstanceCreate(null(), CFArrayGetValueAtIndex(factories, 0), kind)
            }
            Err(_) => busmix_driver_factory(null(), kind),
        } as Driver;
        assert!(!unknown.is_null(), "the factory made nothing");
        let mut driver: Driver = null();
        assert_eq!(
            ((**unknown).query_interface)(unknown, InterfaceId(DRIVER_ID), &mut driver),
            0
        );
        ((**unknown).release)(unknown);
        assert_eq!(((**driver).initialize)(driver, null()), 0);
        driver as usize
    }) as Driver;
    (driver, unsafe { &**driver })
}

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}
const GLOBAL: u32 = kAudioObjectPropertyScopeGlobal;
const INPUT: u32 = kAudioObjectPropertyScopeInput;
const OUTPUT: u32 = kAudioObjectPropertyScopeOutput;

/// Reads a property like the host: its size first, then the data.
fn read(object: u32, selector: u32, scope: u32) -> Result<Vec<u8>, i32> {
    let (d, i) = plug_in();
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
        match (i.get_property_data)(
            d,
            object,
            0,
            &a,
            0,
            null(),
            size,
            &mut used,
            data.as_mut_ptr().cast(),
        ) {
            0 => {}
            e => return Err(e),
        }
        assert_eq!(used, size, "{selector:#x} of {object}");
        assert!(
            data[size as usize..].iter().all(|b| *b == 0xa5),
            "{selector:#x} of {object} wrote too much"
        );
        data.truncate(size as usize);
        Ok(data)
    }
}
fn values<T: Copy>(object: u32, selector: u32, scope: u32) -> Vec<T> {
    let data = read(object, selector, scope)
        .unwrap_or_else(|e| panic!("{selector:#x} of {object}: error {e:#x}"));
    assert_eq!(data.len() % size_of::<T>(), 0);
    data.chunks_exact(size_of::<T>())
        .map(|c| unsafe { c.as_ptr().cast::<T>().read_unaligned() })
        .collect()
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
    let (d, i) = plug_in();
    let text = CFString::from_str(uid);
    let qualifier: *const CFString = &*text;
    let (mut id, mut used) = (0u32, 0);
    let a = address(kAudioPlugInPropertyTranslateUIDToDevice, GLOBAL);
    let e = unsafe {
        (i.get_property_data)(
            d,
            1,
            0,
            &a,
            8,
            (&raw const qualifier).cast(),
            4,
            &mut used,
            (&raw mut id).cast(),
        )
    };
    assert_eq!((e, used), (0, 4));
    id
}

#[test]
fn every_device_is_described_completely() {
    let devices: Vec<u32> = values(1, kAudioPlugInPropertyDeviceList, GLOBAL);
    assert_eq!(devices.len(), CABLES.len() * 2);
    assert_eq!(
        value::<u32>(1, kAudioObjectPropertyClass),
        kAudioPlugInClassID
    );
    let mut uids = vec![];
    for id in devices {
        let uid = string(id, kAudioDevicePropertyDeviceUID);
        assert_eq!(device(&uid), id);
        let hidden = uid.ends_with(":mixer");
        let input = uid.starts_with("busmix:b") != hidden;
        assert_eq!(
            value::<u32>(id, kAudioDevicePropertyIsHidden),
            hidden as u32,
            "{uid}"
        );
        assert!(!string(id, kAudioObjectPropertyName).is_empty());
        for (scope, ours) in [(INPUT, input), (OUTPUT, !input)] {
            let streams: Vec<u32> = values(id, kAudioDevicePropertyStreams, scope);
            assert_eq!(streams.len(), ours as usize, "{uid}");
            let default: Vec<u32> = values(id, kAudioDevicePropertyDeviceCanBeDefaultDevice, scope);
            assert_eq!(default, [(ours && !hidden) as u32], "{uid}");
        }
        let streams: Vec<u32> = values(id, kAudioDevicePropertyStreams, GLOBAL);
        let stream = streams[0];
        assert_eq!(value::<u32>(stream, kAudioObjectPropertyOwner), id);
        assert_eq!(
            value::<u32>(stream, kAudioStreamPropertyDirection),
            input as u32
        );
        let format: AudioStreamBasicDescription = value(stream, kAudioStreamPropertyVirtualFormat);
        assert_eq!(
            (
                format.mSampleRate,
                format.mChannelsPerFrame,
                format.mBytesPerFrame
            ),
            (RATE, 2, 8)
        );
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
            read(stream, selector, GLOBAL)
                .unwrap_or_else(|e| panic!("{selector:#x} of {uid}'s stream: {e:#x}"));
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
    let (d, i) = plug_in();
    let id = device("busmix:b1");
    let set = |rate: f64, size: u32| unsafe {
        let a = address(kAudioDevicePropertyNominalSampleRate, GLOBAL);
        (i.set_property_data)(d, id, 0, &a, 0, null(), size, (&raw const rate).cast())
    };
    assert_eq!(set(RATE, 8), 0);
    assert_ne!(set(44_100.0, 8), 0);
    assert_eq!(set(RATE, 4), kAudioHardwareBadPropertySizeError);
    let a = address(kAudioObjectPropertyName, GLOBAL);
    assert_ne!(
        unsafe { (i.set_property_data)(d, id, 0, &a, 0, null(), 8, null()) },
        0
    );
}

#[test]
fn bad_calls_are_refused() {
    let (d, i) = plug_in();
    let mut unknown: Driver = d;
    unsafe {
        assert_ne!(
            (i.query_interface)(d, InterfaceId([7; 16]), &mut unknown),
            0
        );
        assert!(unknown.is_null());
        assert!(busmix_driver_factory(null(), uuid([7; 16])).is_null());
        let name = address(kAudioObjectPropertyName, GLOBAL);
        for id in [0, 26, 27, 1000, u32::MAX] {
            assert_eq!((i.has_property)(d, id, 0, &name), 0);
            assert_eq!(
                read(id, kAudioObjectPropertyName, GLOBAL),
                Err(kAudioHardwareBadObjectError)
            );
            assert_eq!((i.start_io)(d, id, 0), kAudioHardwareBadObjectError);
            let (mut s, mut h, mut n) = (0.0, 0, 0);
            assert_eq!(
                (i.get_zero_time_stamp)(d, id, 0, &mut s, &mut h, &mut n),
                kAudioHardwareBadObjectError
            );
            assert_ne!(
                (i.do_io_operation)(
                    d,
                    id,
                    id.wrapping_add(1),
                    0,
                    READ,
                    8,
                    null(),
                    null_mut(),
                    null_mut()
                ),
                0
            );
        }
        let id = device("busmix:b1");
        assert_eq!(
            read(id, 0x1234_5678, GLOBAL),
            Err(kAudioHardwareUnknownPropertyError)
        );
        let (mut used, mut small) = (0, 0u32);
        let e = (i.get_property_data)(
            d,
            id,
            0,
            &name,
            0,
            null(),
            4,
            &mut used,
            (&raw mut small).cast(),
        );
        assert_eq!((e, small), (kAudioHardwareBadPropertySizeError, 0));
        assert_ne!(
            (i.get_property_data)(
                d,
                id,
                0,
                null(),
                0,
                null(),
                4,
                &mut used,
                (&raw mut small).cast()
            ),
            0
        );
        // lists are cut to what fits
        let mut two = [0u32; 2];
        let list = address(kAudioPlugInPropertyDeviceList, GLOBAL);
        assert_eq!(
            (i.get_property_data)(
                d,
                1,
                0,
                &list,
                0,
                null(),
                9,
                &mut used,
                two.as_mut_ptr().cast()
            ),
            0
        );
        assert_eq!((used, two), (8, [2, 4]));
    }
}

#[test]
fn the_clock_runs_at_48_khz() {
    let (d, i) = plug_in();
    let stamp = |id| unsafe {
        let (mut sample, mut host, mut seed) = (0.0, 0, 0);
        assert_eq!(
            (i.get_zero_time_stamp)(d, id, 0, &mut sample, &mut host, &mut seed),
            0
        );
        (sample, host, seed)
    };
    let (a, b) = (device("busmix:b1"), device("busmix:in3:mixer"));
    let first = stamp(a);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let last = stamp(a);
    assert!(last.1 <= unsafe { mach_absolute_time() });
    assert_eq!(last, stamp(b), "one clock for all");
    let frames = last.0 - first.0;
    assert_eq!(
        frames % value::<u32>(a, kAudioDevicePropertyZeroTimeStampPeriod) as f64,
        0.0
    );
    // 24 MHz on Apple Silicon, 1 GHz on Intel
    let ticks = if cfg!(target_arch = "aarch64") {
        24e6
    } else {
        1e9
    };
    let rate = frames / ((last.1 - first.1) as f64 / ticks);
    assert!(frames > 0.0 && (rate - RATE).abs() < 0.01, "{rate} Hz");
}

/// One IO operation at a sample time.
fn io(id: u32, operation: u32, time: f64, audio: &mut [[f32; 2]]) -> i32 {
    let (d, i) = plug_in();
    let mut cycle: CycleInfo = unsafe { std::mem::zeroed() };
    cycle.input.mSampleTime = time;
    cycle.output.mSampleTime = time;
    let (mut will, mut in_place) = (0, 0);
    let n = audio.len() as u32;
    unsafe {
        assert_eq!(
            (i.will_do_io_operation)(d, id, 0, operation, &mut will, &mut in_place),
            0
        );
        assert_eq!((i.begin_io_operation)(d, id, 0, operation, n, &cycle), 0);
        let e = (i.do_io_operation)(
            d,
            id,
            id + 1,
            0,
            operation,
            n,
            &cycle,
            audio.as_mut_ptr().cast(),
            null_mut(),
        );
        assert_eq!((i.end_io_operation)(d, id, 0, operation, n, &cycle), 0);
        assert_eq!(
            e == 0,
            will == 1,
            "says it will do {operation:#x}: {will}, but returns {e:#x}"
        );
        e
    }
}

#[test]
fn audio_passes_through_every_cable_in_one_direction() {
    for (n, cable) in CABLES.iter().enumerate() {
        let (theirs, ours) = (device(cable.uid), device(&format!("{}:mixer", cable.uid)));
        let (from, to) = if cable.microphone {
            (ours, theirs)
        } else {
            (theirs, ours)
        };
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
            assert!(
                block
                    .iter()
                    .enumerate()
                    .all(|(i, f)| *f == sample(heard + i)),
                "{} at {heard}",
                cable.uid
            );
            heard += 512;
        }
        // nobody writes any more: silence, not the old audio again
        let mut block = [[9.0; 2]; 512];
        io(to, READ, 1e6 + (written + 16_384) as f64, &mut block);
        assert!(
            block.iter().all(|f| *f == [0.0; 2]),
            "{} repeats itself",
            cable.uid
        );
        // the writer returns much later: only what it writes now
        io(from, WRITE, 2e6, &mut [[0.5; 2]; 256]);
        io(to, READ, 2e6 - 256.0, &mut block);
        assert!(
            block[..256].iter().all(|f| *f == [0.0; 2])
                && block[256..].iter().all(|f| *f == [0.5; 2])
        );
        // a short gap is silent
        io(from, WRITE, 2e6 + 300.0, &mut [[0.25; 2]; 212]);
        io(to, READ, 2e6, &mut block);
        assert_eq!(
            [block[255], block[256], block[299], block[300]],
            [[0.5; 2], [0.0; 2], [0.0; 2], [0.25; 2]]
        );
    }
}

#[test]
fn a_device_runs_while_anyone_uses_it() {
    let (d, i) = plug_in();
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

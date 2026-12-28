//! The devices and streams, and their properties.

use crate::ring::Ring;
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

pub const RATE: f64 = 48_000.0;
/// Frames between the clock's reference points. At least 10923.
const PERIOD: u32 = 16_384;
const PLUG_IN: AudioObjectID = 1;
const MAIN: u32 = kAudioObjectPropertyElementMain;

pub struct Cable {
    /// The UID of the device applications see. The mixer's side has `:mixer` after it.
    pub uid: &'static str,
    pub name: &'static str,
    /// Applications record from it, rather than play to it
    pub microphone: bool,
}

pub const CABLES: [Cable; 6] = [
    Cable {
        uid: "busmix:b1",
        name: "Busmix B1",
        microphone: true,
    },
    Cable {
        uid: "busmix:b2",
        name: "Busmix B2",
        microphone: true,
    },
    Cable {
        uid: "busmix:b3",
        name: "Busmix B3",
        microphone: true,
    },
    Cable {
        uid: "busmix:in1",
        name: "Busmix In 1",
        microphone: false,
    },
    Cable {
        uid: "busmix:in2",
        name: "Busmix In 2",
        microphone: false,
    },
    Cable {
        uid: "busmix:in3",
        name: "Busmix In 3",
        microphone: false,
    },
];

static RINGS: [Ring; CABLES.len()] = [const { Ring::new() }; CABLES.len()];
static RUNNING: [AtomicU32; CABLES.len() * 2] = [const { AtomicU32::new(0) }; CABLES.len() * 2];
static CLOCK_START: AtomicU64 = AtomicU64::new(0);

/// Devices have even IDs from 2, each followed by its stream.
#[derive(Clone, Copy, PartialEq)]
enum Object {
    PlugIn,
    Device(Side),
    Stream(Side),
}

/// One end of a cable.
#[derive(Clone, Copy, PartialEq)]
struct Side {
    cable: usize,
    mixer: bool,
}

impl Side {
    fn index(self) -> usize {
        self.cable * 2 + self.mixer as usize
    }
    fn device(self) -> AudioObjectID {
        2 + 2 * self.index() as u32
    }
    fn input(self) -> bool {
        CABLES[self.cable].microphone != self.mixer
    }
    fn uid(self) -> String {
        format!(
            "{}{}",
            CABLES[self.cable].uid,
            if self.mixer { ":mixer" } else { "" }
        )
    }
    fn name(self) -> String {
        format!(
            "{}{}",
            CABLES[self.cable].name,
            if self.mixer { " (mixer)" } else { "" }
        )
    }
}

fn sides() -> impl Iterator<Item = Side> {
    (0..CABLES.len()).flat_map(|cable| [false, true].map(|mixer| Side { cable, mixer }))
}

fn object(id: AudioObjectID) -> Option<Object> {
    if id == PLUG_IN {
        return Some(Object::PlugIn);
    }
    let index = (id.checked_sub(2)? / 2) as usize;
    let side = Side {
        cable: index / 2,
        mixer: index % 2 == 1,
    };
    (side.cable < CABLES.len()).then_some(if id % 2 == 0 {
        Object::Device(side)
    } else {
        Object::Stream(side)
    })
}

fn device(id: AudioObjectID) -> Option<Side> {
    match object(id) {
        Some(Object::Device(side)) => Some(side),
        _ => None,
    }
}

pub fn is_device(id: AudioObjectID) -> bool {
    device(id).is_some()
}
pub fn is_input(id: AudioObjectID) -> Option<bool> {
    device(id).map(Side::input)
}
/// The audio of a valid device's cable.
pub fn ring(id: AudioObjectID) -> &'static Ring {
    &RINGS[(id as usize - 2) / 4]
}
pub fn count_running(id: AudioObjectID, start: bool) -> bool {
    let Some(side) = device(id) else { return false };
    let count = &RUNNING[side.index()];
    let _ = count.try_update(Relaxed, Relaxed, |n| {
        Some(if start { n + 1 } else { n.saturating_sub(1) })
    });
    true
}

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    /// Nanoseconds per tick, as a fraction
    fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
}

fn ticks_per_period() -> f64 {
    static TICKS: AtomicU64 = AtomicU64::new(0);
    let known = TICKS.load(Relaxed);
    if known != 0 {
        return f64::from_bits(known);
    }
    let mut base = [1u32; 2];
    unsafe { mach_timebase_info(&mut base) };
    let [numerator, denominator] = base.map(f64::from);
    let ticks = 1e9 / RATE * PERIOD as f64 * denominator / numerator;
    TICKS.store(ticks.to_bits(), Relaxed);
    ticks
}

fn host_time() -> u64 {
    unsafe { mach_absolute_time() }
}

/// All devices share one clock, which never restarts: the two ends of a cable must agree on the time.
pub fn start_clock() {
    ticks_per_period();
    let _ = CLOCK_START.compare_exchange(0, host_time(), Relaxed, Relaxed);
}

/// The last multiple of `PERIOD` that has passed: its sample time and host time.
pub fn zero_time_stamp() -> (f64, u64) {
    let (start, ticks) = (CLOCK_START.load(Relaxed), ticks_per_period());
    let periods = (host_time().saturating_sub(start) as f64 / ticks).floor();
    (periods * PERIOD as f64, start + (periods * ticks) as u64)
}

pub enum Value {
    Text(String),
    /// Plain data, made of elements of this size
    Bytes {
        bytes: Vec<u8>,
        element: usize,
    },
}

impl Value {
    pub fn size(&self) -> usize {
        match self {
            Value::Text(_) => size_of::<usize>(),
            Value::Bytes { bytes, .. } => bytes.len(),
        }
    }
}

pub enum Failure {
    Object,
    Property,
    Qualifier,
}

fn list<T: Copy>(items: &[T]) -> Value {
    let bytes =
        unsafe { std::slice::from_raw_parts(items.as_ptr().cast::<u8>(), size_of_val(items)) };
    Value::Bytes {
        bytes: bytes.to_vec(),
        element: size_of::<T>(),
    }
}
fn one<T: Copy>(item: T) -> Value {
    list(&[item])
}
fn text(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}

fn format() -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: RATE,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 8,
        mFramesPerPacket: 1,
        mBytesPerFrame: 8,
        mChannelsPerFrame: 2,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

fn rates() -> AudioValueRange {
    AudioValueRange {
        mMinimum: RATE,
        mMaximum: RATE,
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioStreamRangedDescription {
    format: AudioStreamBasicDescription,
    rates: AudioValueRange,
}

/// `AudioChannelLayout` with two channels
#[repr(C)]
#[derive(Clone, Copy)]
struct StereoLayout {
    tag: u32,
    bitmap: u32,
    count: u32,
    channels: [AudioChannelDescription; 2],
}

fn layout() -> StereoLayout {
    let channel = |label| AudioChannelDescription {
        mChannelLabel: label,
        mChannelFlags: AudioChannelFlags(0),
        mCoordinates: [0.0; 3],
    };
    StereoLayout {
        tag: kAudioChannelLayoutTag_UseChannelDescriptions,
        bitmap: 0,
        count: 2,
        channels: [
            channel(kAudioChannelLabel_Left),
            channel(kAudioChannelLabel_Right),
        ],
    }
}

/// `uid` is only for translating one to a device.
pub fn get(
    id: AudioObjectID,
    address: &AudioObjectPropertyAddress,
    uid: Option<&str>,
) -> Result<Value, Failure> {
    let object = object(id).ok_or(Failure::Object)?;
    let selector = address.mSelector;
    let common = match selector {
        kAudioObjectPropertyManufacturer => Some(text("Busmix")),
        kAudioObjectPropertyCustomPropertyInfoList => {
            Some(list::<AudioServerPlugInCustomPropertyInfo>(&[]))
        }
        _ => None,
    };
    if let Some(value) = common {
        return Ok(value);
    }
    match object {
        Object::PlugIn => plug_in(selector, uid),
        Object::Device(side) => device_property(side, address),
        Object::Stream(side) => stream(side, selector).ok_or(Failure::Property),
    }
}

fn plug_in(selector: u32, uid: Option<&str>) -> Result<Value, Failure> {
    let devices = || list(&sides().map(Side::device).collect::<Vec<_>>());
    Ok(match selector {
        kAudioObjectPropertyBaseClass => one(kAudioObjectClassID),
        kAudioObjectPropertyClass => one(kAudioPlugInClassID),
        kAudioObjectPropertyOwner => one(kAudioObjectUnknown),
        kAudioObjectPropertyName => text("Busmix"),
        kAudioObjectPropertyOwnedObjects | kAudioPlugInPropertyDeviceList => devices(),
        kAudioPlugInPropertyBoxList | kAudioPlugInPropertyClockDeviceList => {
            list::<AudioObjectID>(&[])
        }
        kAudioPlugInPropertyResourceBundle => text(""),
        kAudioPlugInPropertyTranslateUIDToDevice => {
            let uid = uid.ok_or(Failure::Qualifier)?;
            one(sides()
                .find(|s| s.uid() == uid)
                .map_or(kAudioObjectUnknown, Side::device))
        }
        _ => return Err(Failure::Property),
    })
}

fn device_property(side: Side, address: &AudioObjectPropertyAddress) -> Result<Value, Failure> {
    // the scope whose stream this device has, or the global one
    let ours = address.mScope == kAudioObjectPropertyScopeGlobal
        || address.mScope
            == if side.input() {
                kAudioObjectPropertyScopeInput
            } else {
                kAudioObjectPropertyScopeOutput
            };
    let streams: &[u32] = if ours { &[side.device() + 1] } else { &[] };
    Ok(match address.mSelector {
        kAudioObjectPropertyBaseClass => one(kAudioObjectClassID),
        kAudioObjectPropertyClass => one(kAudioDeviceClassID),
        kAudioObjectPropertyOwner => one(PLUG_IN),
        kAudioObjectPropertyName => text(side.name()),
        kAudioObjectPropertyElementName if address.mElement != MAIN => {
            text(if address.mElement == 1 {
                "Left"
            } else {
                "Right"
            })
        }
        kAudioObjectPropertyOwnedObjects | kAudioDevicePropertyStreams => list(streams),
        kAudioObjectPropertyControlList => list::<AudioObjectID>(&[]),
        kAudioDevicePropertyDeviceUID => text(side.uid()),
        kAudioDevicePropertyModelUID => text("busmix:cable"),
        kAudioDevicePropertyTransportType => one(kAudioDeviceTransportTypeVirtual),
        kAudioDevicePropertyRelatedDevices => list(&[side.device()]),
        // the same for all our devices: they run on one clock
        kAudioDevicePropertyClockDomain => one(0x6275_736d_u32),
        kAudioDevicePropertyDeviceIsAlive => one(1u32),
        kAudioDevicePropertyDeviceIsRunning => {
            one((RUNNING[side.index()].load(Relaxed) > 0) as u32)
        }
        kAudioDevicePropertyDeviceCanBeDefaultDevice => one((ours && !side.mixer) as u32),
        kAudioDevicePropertyDeviceCanBeDefaultSystemDevice => {
            one((ours && !side.mixer && !side.input()) as u32)
        }
        kAudioDevicePropertyLatency | kAudioDevicePropertySafetyOffset => one(0u32),
        kAudioDevicePropertyNominalSampleRate => one(RATE),
        kAudioDevicePropertyAvailableNominalSampleRates => one(rates()),
        kAudioDevicePropertyIsHidden => one(side.mixer as u32),
        kAudioDevicePropertyPreferredChannelsForStereo => one([1u32, 2]),
        kAudioDevicePropertyPreferredChannelLayout => one(layout()),
        kAudioDevicePropertyZeroTimeStampPeriod => one(PERIOD),
        kAudioDevicePropertyClockIsStable => one(1u32),
        _ => return Err(Failure::Property),
    })
}

fn stream(side: Side, selector: u32) -> Option<Value> {
    Some(match selector {
        kAudioObjectPropertyBaseClass => one(kAudioObjectClassID),
        kAudioObjectPropertyClass => one(kAudioStreamClassID),
        kAudioObjectPropertyOwner => one(side.device()),
        kAudioObjectPropertyOwnedObjects => list::<AudioObjectID>(&[]),
        kAudioObjectPropertyName => text(side.name()),
        kAudioStreamPropertyIsActive => one(1u32),
        kAudioStreamPropertyDirection => one(side.input() as u32),
        kAudioStreamPropertyTerminalType => one(match (side.mixer, side.input()) {
            (true, _) => kAudioStreamTerminalTypeLine,
            (false, true) => kAudioStreamTerminalTypeMicrophone,
            (false, false) => kAudioStreamTerminalTypeSpeaker,
        }),
        kAudioStreamPropertyStartingChannel => one(1u32),
        kAudioDevicePropertyLatency => one(0u32),
        kAudioStreamPropertyVirtualFormat | kAudioStreamPropertyPhysicalFormat => one(format()),
        kAudioStreamPropertyAvailableVirtualFormats
        | kAudioStreamPropertyAvailablePhysicalFormats => one(AudioStreamRangedDescription {
            format: format(),
            rates: rates(),
        }),
        _ => return None,
    })
}

pub fn settable(selector: u32) -> bool {
    matches!(
        selector,
        kAudioDevicePropertyNominalSampleRate
            | kAudioStreamPropertyVirtualFormat
            | kAudioStreamPropertyPhysicalFormat
            | kAudioStreamPropertyIsActive
    )
}

pub fn accepts(selector: u32, current: &[u8], wanted: &[u8]) -> bool {
    // a client may stop using a stream; that's its own business
    selector == kAudioStreamPropertyIsActive || current == wanted
}

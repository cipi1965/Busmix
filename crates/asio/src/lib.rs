//! The ASIO interface, after the headers in `kit`, and a way to use its drivers.
//!
//! ASIO is a registered trademark of Steinberg Media Technologies GmbH.

#[cfg(windows)]
mod check;
#[cfg(windows)]
mod host;
mod sample;

#[cfg(windows)]
pub use check::{Window, check};
#[cfg(windows)]
pub use host::{Driver, Entry, Sizes, installed};
pub use sample::Sample;

use std::ffi::{c_char, c_void};

/// What a driver has, as found out by trying it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Checked {
    pub inputs: usize,
    pub outputs: usize,
    pub rate: u32,
}

/// Busmix's own driver
pub const BUSMIX: u128 = 0x5c0be0cf_7d0e_4a8c_9b5e_6b1f3a92d417;

/// The one for tests
pub const LOOPBACK: u128 = 0x9d0a3ac1_41c6_4d0b_8f0e_52b7c1e6a804;

pub const OK: i32 = 0;
/// What `future` returns instead
pub const SUCCESS: i32 = 0x3f48_47a0;
pub const NOT_PRESENT: i32 = -1000;
pub const HARDWARE_MALFUNCTION: i32 = -999;
pub const INVALID_PARAMETER: i32 = -998;
pub const INVALID_MODE: i32 = -997;
pub const NOT_ADVANCING: i32 = -996;
pub const NO_CLOCK: i32 = -995;

/// Selectors of [`Callbacks::message`]
pub mod message {
    pub const SELECTOR_SUPPORTED: i32 = 1;
    pub const ENGINE_VERSION: i32 = 2;
    pub const RESET_REQUEST: i32 = 3;
    pub const BUFFER_SIZE_CHANGE: i32 = 4;
    pub const RESYNC_REQUEST: i32 = 5;
    pub const LATENCIES_CHANGED: i32 = 6;
    pub const SUPPORTS_TIME_INFO: i32 = 7;
    pub const OVERLOAD: i32 = 15;
}

/// Selector of [`Vtable::future`]
pub const CAN_TIME_INFO: i32 = 10;

/// 64 bits, the upper half first
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Long {
    pub high: u32,
    pub low: u32,
}
impl From<u64> for Long {
    fn from(value: u64) -> Self {
        Self { high: (value >> 32) as u32, low: value as u32 }
    }
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
pub struct TimeCode {
    pub speed: f64,
    pub samples: Long,
    pub flags: u32,
    pub future: [[u32; 8]; 2],
}

/// [`TimeInfo::flags`]: the system's time, the position and the rate are there
pub const TIME_VALID: u32 = 1 | 2 | 4;

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
pub struct TimeInfo {
    pub speed: f64,
    /// In nanoseconds, like `timeGetTime`
    pub system_time: Long,
    pub position: Long,
    pub rate: f64,
    pub flags: u32,
    pub reserved: [u32; 3],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
pub struct Time {
    pub reserved: [i32; 4],
    pub info: TimeInfo,
    pub code: TimeCode,
}

/// What a driver calls. There's nothing to tell which driver it is.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct Callbacks {
    pub switch: unsafe extern "C" fn(half: i32, direct: i32),
    pub rate_changed: unsafe extern "C" fn(rate: f64),
    pub message: unsafe extern "C" fn(selector: i32, value: i32, message: *mut c_void, more: *mut f64) -> i32,
    pub switch_with_time: unsafe extern "C" fn(time: *mut Time, half: i32, direct: i32) -> *mut Time,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct ClockSource {
    pub index: i32,
    pub channel: i32,
    pub group: i32,
    pub current: i32,
    pub name: [c_char; 32],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
pub struct ChannelInfo {
    pub channel: i32,
    pub input: i32,
    pub active: i32,
    pub group: i32,
    pub kind: i32,
    pub name: [c_char; 32],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct BufferInfo {
    pub input: i32,
    pub channel: i32,
    pub halves: [*mut c_void; 2],
}

impl BufferInfo {
    /// For the first so many inputs and outputs, to be filled in by the driver
    pub fn all(inputs: usize, outputs: usize) -> Vec<Self> {
        let side = |input: bool, count: usize| {
            let info = move |channel| Self { input: input as i32, channel, halves: [std::ptr::null_mut(); 2] };
            (0..count as i32).map(info)
        };
        side(true, inputs).chain(side(false, outputs)).collect()
    }
}

const _: () = {
    assert!(size_of::<ChannelInfo>() == 52 && size_of::<ClockSource>() == 48);
    assert!(size_of::<Time>() == 148 && size_of::<TimeInfo>() == 48 && size_of::<TimeCode>() == 84);
    assert!(size_of::<*mut c_void>() != 8 || size_of::<BufferInfo>() == 24 && size_of::<Callbacks>() == 32);
};

/// What a driver's object points to first. `T` is that object.
#[repr(C)]
pub struct Vtable<T> {
    pub query: unsafe extern "system" fn(*mut T, id: *const u128, to: *mut *mut c_void) -> i32,
    pub add_ref: unsafe extern "system" fn(*mut T) -> u32,
    pub release: unsafe extern "system" fn(*mut T) -> u32,
    pub init: unsafe extern "system" fn(*mut T, window: *mut c_void) -> i32,
    /// 32 bytes with a zero at the end
    pub name: unsafe extern "system" fn(*mut T, *mut c_char),
    pub version: unsafe extern "system" fn(*mut T) -> i32,
    /// 124 bytes with a zero at the end
    pub error: unsafe extern "system" fn(*mut T, *mut c_char),
    pub start: unsafe extern "system" fn(*mut T) -> i32,
    pub stop: unsafe extern "system" fn(*mut T) -> i32,
    pub channels: unsafe extern "system" fn(*mut T, inputs: *mut i32, outputs: *mut i32) -> i32,
    pub latencies: unsafe extern "system" fn(*mut T, input: *mut i32, output: *mut i32) -> i32,
    pub buffer_size:
        unsafe extern "system" fn(*mut T, least: *mut i32, most: *mut i32, best: *mut i32, step: *mut i32) -> i32,
    pub can_rate: unsafe extern "system" fn(*mut T, f64) -> i32,
    pub rate: unsafe extern "system" fn(*mut T, *mut f64) -> i32,
    pub set_rate: unsafe extern "system" fn(*mut T, f64) -> i32,
    pub clocks: unsafe extern "system" fn(*mut T, *mut ClockSource, count: *mut i32) -> i32,
    pub set_clock: unsafe extern "system" fn(*mut T, i32) -> i32,
    pub position: unsafe extern "system" fn(*mut T, samples: *mut Long, time: *mut Long) -> i32,
    pub channel_info: unsafe extern "system" fn(*mut T, *mut ChannelInfo) -> i32,
    pub create_buffers:
        unsafe extern "system" fn(*mut T, *mut BufferInfo, count: i32, size: i32, *const Callbacks) -> i32,
    pub dispose_buffers: unsafe extern "system" fn(*mut T) -> i32,
    pub panel: unsafe extern "system" fn(*mut T) -> i32,
    pub future: unsafe extern "system" fn(*mut T, selector: i32, *mut c_void) -> i32,
    pub output_ready: unsafe extern "system" fn(*mut T) -> i32,
}

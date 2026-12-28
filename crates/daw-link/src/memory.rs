//! The memory all of them see. It's all zeros at first.

use crate::{CHANNELS, CLIENTS, Result};
use busmix_plugin_link::{Map, Signal};
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64};

/// Frames of each channel. More than the largest period, block and delay together.
pub(crate) const RING: usize = 16_384;
/// Bytes of a strip's name
pub(crate) const NAME: usize = 64;
/// Changes with anything in here, so that a driver and a mixer that don't fit never meet
#[cfg(windows)]
const VERSION: u32 = 1;

#[repr(C, align(128))]
pub(crate) struct Apart(pub AtomicU64);

/// Only one side writes a sample, and the others read it only once a count says that it's there.
#[repr(C)]
pub(crate) struct Ring([UnsafeCell<f32>; RING]);

impl Ring {
    /// Safety: nothing else writes these meanwhile, or what's read isn't used.
    pub unsafe fn read(&self, at: u64, to: impl Iterator<Item = impl FnOnce(f32)>) {
        for (i, to) in to.enumerate() {
            to(unsafe { self.0[(at as usize).wrapping_add(i) % RING].get().read_volatile() });
        }
    }
    /// Safety: nothing else uses these meanwhile.
    pub unsafe fn write(&self, at: u64, from: impl Iterator<Item = f32>) {
        for (i, sample) in from.enumerate() {
            unsafe { self.0[(at as usize).wrapping_add(i) % RING].get().write_volatile(sample) };
        }
    }
}

#[repr(C)]
pub(crate) struct Label {
    pub text: [AtomicU8; NAME],
    /// Of the channel in its strip, from 1
    pub number: AtomicU32,
}

#[repr(C)]
pub(crate) struct Side {
    pub count: AtomicU32,
    pub labels: [Label; CHANNELS],
}

#[repr(C)]
pub(crate) struct Place {
    /// The program's process, or 0
    pub owner: AtomicU32,
    /// The table it runs with, or 0 while it doesn't run
    pub table: AtomicU32,
    /// Its sound is there from `from` until `written`
    pub from: Apart,
    pub written: Apart,
    /// Times the engine needed what wasn't there
    pub late: AtomicU64,
    pub rings: [Ring; CHANNELS],
}

#[repr(C)]
pub(crate) struct Shared {
    /// The mixer's process, or 0
    pub server: AtomicU32,
    /// Frames the engine has finished. It never goes back.
    pub clock: Apart,
    /// The engine's largest block, and what all its blocks are multiples of
    pub block: AtomicU32,
    pub unit: AtomicU32,
    /// Goes up when these start again
    pub blocks: AtomicU32,
    /// Goes up by 2 with each change of what follows, and is odd meanwhile. 0 if there never was any.
    pub table: AtomicU32,
    pub rate: AtomicU32,
    /// What programs play to the mixer, and what they record from it
    pub sides: [Side; 2],
    pub rings: [Ring; CHANNELS],
    pub places: [Place; CLIENTS],
}

enum Held {
    /// For programs
    #[cfg_attr(not(windows), allow(dead_code, reason = "only Windows has such drivers"))]
    Map(Map),
    /// Within one program
    Own(*mut Shared),
}

pub struct Memory {
    held: Held,
    /// Wakes each client, if they're in other programs
    pub(crate) signals: Vec<Signal>,
}

unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    /// The one that all programs of a user share. The mixer creates it, or takes over what programs still hold.
    #[cfg(windows)]
    pub fn create() -> Result<Self> {
        Self::named(true)
    }
    #[cfg(windows)]
    pub fn open() -> Result<Self> {
        Self::named(false)
    }
    #[cfg(windows)]
    fn named(create: bool) -> Result<Self> {
        let map = Map::new(&format!("Local\\Busmix-DAW-{VERSION}"), size_of::<Shared>(), create)?;
        let signal = |i| Signal::create(&format!("Local\\Busmix-DAW-{VERSION}-{i}"));
        Ok(Self { held: Held::Map(map), signals: (0..CLIENTS).map(signal).collect::<Result<_>>()? })
    }
    /// One that nobody else sees, for tests.
    pub fn private() -> Result<Self> {
        let layout = std::alloc::Layout::new::<Shared>();
        let start = unsafe { std::alloc::alloc_zeroed(layout) }.cast::<Shared>();
        if start.is_null() {
            return Err("there's no memory left".into());
        }
        Ok(Self { held: Held::Own(start), signals: vec![] })
    }
    pub(crate) fn shared(&self) -> &Shared {
        // as large as that, and any content is valid
        match &self.held {
            Held::Map(map) => unsafe { map.start.cast::<Shared>().as_ref() },
            Held::Own(start) => unsafe { &**start },
        }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        if let Held::Own(start) = self.held {
            unsafe { std::alloc::dealloc(start.cast(), std::alloc::Layout::new::<Shared>()) };
        }
    }
}

/// Whether a process still runs.
#[cfg(windows)]
pub(crate) fn runs(process: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, process) {
            Ok(handle) => {
                let runs = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
                let _ = CloseHandle(handle);
                runs
            }
            // one of an administrator can't be opened, but it's there
            Err(e) => e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
        }
    }
}
#[cfg(not(windows))]
pub(crate) fn runs(_process: u32) -> bool {
    true
}

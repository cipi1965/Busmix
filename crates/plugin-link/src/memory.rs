//! Memory and wake-ups that two programs share.

use crate::Result;
use busmix_engine::{BUSES, Frame, INPUTS};
use std::cell::UnsafeCell;
use std::ptr::NonNull;
use std::sync::atomic::AtomicU64;

/// One for each input, then one for each bus
pub const LANES: usize = INPUTS + BUSES;
/// Frames each way. Memory that's never used costs nothing.
pub(crate) const RING: usize = 16_384;

#[repr(C, align(128))]
#[derive(Default)]
pub(crate) struct Apart(pub AtomicU64);

/// All zeros at first.
#[repr(C, align(128))]
pub(crate) struct Ring {
    /// Frames the mixer has written to `input`
    pub sent: Apart,
    /// Frames of those that are finished, in `output`
    pub done: Apart,
    /// The key of the plugin that works on it now, or 0
    pub current: Apart,
    pub input: Samples,
    pub output: Samples,
}

/// Only one side writes a frame, and the other reads it only once `sent` or `done` says so.
#[repr(C)]
pub(crate) struct Samples([UnsafeCell<Frame>; RING]);

impl Samples {
    /// Safety: nothing else writes these frames meanwhile.
    pub unsafe fn read(&self, at: u64, to: &mut [Frame]) {
        for (i, frame) in to.iter_mut().enumerate() {
            *frame = unsafe { *self.0[(at as usize).wrapping_add(i) % RING].get() };
        }
    }
    /// Safety: nothing else uses these frames meanwhile.
    pub unsafe fn write(&self, at: u64, from: &[Frame]) {
        for (i, frame) in from.iter().enumerate() {
            unsafe { *self.0[(at as usize).wrapping_add(i) % RING].get() = *frame };
        }
    }
}

#[repr(C)]
pub(crate) struct Shared {
    /// The key of the plugin that ended the program
    pub culprit: AtomicU64,
    pub lanes: [Ring; LANES],
}

/// The memory both programs see.
pub struct Memory(system::Map);

unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    pub fn create(name: &str) -> Result<Self> {
        system::Map::new(name, size_of::<Shared>(), true).map(Self)
    }
    /// Its name is free again after this.
    pub fn open(name: &str) -> Result<Self> {
        system::Map::new(name, size_of::<Shared>(), false).map(Self)
    }
    pub(crate) fn shared(&self) -> &Shared {
        // as large as that, and any content is valid
        unsafe { self.0.start.cast::<Shared>().as_ref() }
    }
    pub fn culprit(&self) -> &AtomicU64 {
        &self.shared().culprit
    }
    /// The frames a lane has got and finished, and the plugin that's at it.
    pub fn progress(&self, lane: usize) -> (u64, u64, u64) {
        use std::sync::atomic::Ordering::Acquire;
        let ring = &self.shared().lanes[lane];
        let done = ring.done.0.load(Acquire);
        (ring.sent.0.load(Acquire), done, ring.current.0.load(Acquire))
    }
}

/// Wakes a thread of the other program.
pub struct Signal(system::Signal);

unsafe impl Send for Signal {}
unsafe impl Sync for Signal {}

impl Signal {
    pub fn create(name: &str) -> Result<Self> {
        system::Signal::new(name, true).map(Self)
    }
    /// Its name is free again after this.
    pub fn open(name: &str) -> Result<Self> {
        system::Signal::new(name, false).map(Self)
    }
    /// Never waits.
    pub fn raise(&self) {
        self.0.raise();
    }
    pub fn wait(&self) {
        self.0.wait();
    }
    /// Waits only so long.
    #[cfg(windows)]
    pub fn wait_for(&self, most: std::time::Duration) {
        self.0.wait_for(most);
    }
}

pub use system::Map;

#[cfg(target_os = "macos")]
mod system {
    use super::*;
    use std::ffi::CString;

    fn failed(what: &str) -> String {
        format!("{what}: {}", std::io::Error::last_os_error())
    }

    /// Memory under a name.
    pub struct Map {
        pub start: NonNull<u8>,
        size: usize,
        /// Whoever creates it takes the name away, if the other side didn't
        name: Option<CString>,
    }
    impl Map {
        pub fn new(name: &str, size: usize, create: bool) -> Result<Self> {
            let name = CString::new(name).map_err(|e| e.to_string())?;
            let flags = libc::O_RDWR | if create { libc::O_CREAT | libc::O_EXCL } else { 0 };
            unsafe {
                let file = libc::shm_open(name.as_ptr(), flags, 0o600 as libc::c_uint);
                if file < 0 {
                    return Err(failed("shared memory"));
                }
                if !create {
                    libc::shm_unlink(name.as_ptr());
                }
                let sized = !create || libc::ftruncate(file, size as libc::off_t) == 0;
                let protection = libc::PROT_READ | libc::PROT_WRITE;
                let start = if sized {
                    libc::mmap(std::ptr::null_mut(), size, protection, libc::MAP_SHARED, file, 0)
                } else {
                    libc::MAP_FAILED
                };
                let problem = failed("shared memory");
                libc::close(file);
                match NonNull::new(start.cast()).filter(|_| start != libc::MAP_FAILED) {
                    Some(start) => Ok(Self { start, size, name: create.then_some(name) }),
                    None => {
                        libc::shm_unlink(name.as_ptr());
                        Err(problem)
                    }
                }
            }
        }
    }
    impl Drop for Map {
        fn drop(&mut self) {
            unsafe {
                libc::munmap(self.start.as_ptr().cast(), self.size);
                if let Some(name) = &self.name {
                    libc::shm_unlink(name.as_ptr());
                }
            }
        }
    }

    pub struct Signal(*mut libc::sem_t, Option<CString>);
    impl Signal {
        pub fn new(name: &str, create: bool) -> Result<Self> {
            let name = CString::new(name).map_err(|e| e.to_string())?;
            let flags = if create { libc::O_CREAT | libc::O_EXCL } else { 0 };
            let signal = unsafe { libc::sem_open(name.as_ptr(), flags, 0o600 as libc::c_uint, 0 as libc::c_uint) };
            if signal == libc::SEM_FAILED {
                return Err(failed("semaphore"));
            }
            if !create {
                unsafe { libc::sem_unlink(name.as_ptr()) };
            }
            Ok(Self(signal, create.then_some(name)))
        }
        pub fn raise(&self) {
            unsafe { libc::sem_post(self.0) };
        }
        pub fn wait(&self) {
            unsafe { libc::sem_wait(self.0) };
        }
    }
    impl Drop for Signal {
        fn drop(&mut self) {
            unsafe {
                libc::sem_close(self.0);
                if let Some(name) = &self.1 {
                    libc::sem_unlink(name.as_ptr());
                }
            }
        }
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::System::Memory::*;
    use windows::Win32::System::Threading::*;
    use windows::core::HSTRING;

    /// Memory under a name. Created again while something still has it, it's the same.
    pub struct Map {
        pub start: NonNull<u8>,
        handle: HANDLE,
    }
    impl Map {
        pub fn new(name: &str, size: usize, create: bool) -> Result<Self> {
            let failed = |e: windows::core::Error| format!("shared memory: {e}");
            unsafe {
                let name = HSTRING::from(name);
                let handle = if create {
                    CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size as u32, &name)
                } else {
                    OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, &name)
                };
                let handle = handle.map_err(failed)?;
                let view = MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, size);
                match NonNull::new(view.Value.cast()) {
                    Some(start) => Ok(Self { start, handle }),
                    None => {
                        let problem = failed(windows::core::Error::from_win32());
                        let _ = CloseHandle(handle);
                        Err(problem)
                    }
                }
            }
        }
    }
    impl Drop for Map {
        fn drop(&mut self) {
            unsafe {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.start.as_ptr().cast() });
                let _ = CloseHandle(self.handle);
            }
        }
    }

    pub struct Signal(HANDLE);
    impl Signal {
        pub fn new(name: &str, create: bool) -> Result<Self> {
            let name = HSTRING::from(name);
            let handle = unsafe {
                if create {
                    CreateEventW(None, false, false, &name)
                } else {
                    OpenEventW(EVENT_ALL_ACCESS, false, &name)
                }
            };
            handle.map(Self).map_err(|e| format!("event: {e}"))
        }
        pub fn raise(&self) {
            let _ = unsafe { SetEvent(self.0) };
        }
        pub fn wait(&self) {
            unsafe { WaitForSingleObject(self.0, INFINITE) };
        }
        pub fn wait_for(&self, most: std::time::Duration) {
            unsafe { WaitForSingleObject(self.0, most.as_millis() as u32) };
        }
    }
    impl Drop for Signal {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

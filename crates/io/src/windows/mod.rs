//! WASAPI devices and applications, and virtual devices through usbip-win2.

mod apps;
mod asio;
mod route;
mod usbip;
mod virtual_usb;
mod wasapi;

pub use apps::{app_name, apps, listeners, recorders};
pub use asio::{show_panel, try_device, try_devices};
pub use route::{HEARS, PASSES, Router, can_share, default_outputs, set_default_output, usual_microphone};
pub use virtual_usb::{is_own_output, open_virtual_microphone, open_virtual_output, output_of, set_cables};
pub use wasapi::{Dial, open_app, raw, volume};

use crate::stream::{InputFn, OutputFn, Shape, Stream};
use crate::{ASIO, Device, Result, Sound};
use busmix_daw_link::Memory;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Threading::*;
use windows::core::w;

fn at(call: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| match e.code().0 as u32 {
        0x8889_0004 => "the device was disconnected or its settings changed".into(),
        0x8889_000a => "another program uses the device exclusively".into(),
        0x8007_0005 => "Windows doesn't allow it (Settings > Privacy > Microphone)".into(),
        _ => format!("{call}: {e}"),
    }
}

/// ASIO devices, then those of Windows.
pub fn devices() -> Result<Vec<Device>> {
    let mut all = asio::devices();
    all.extend(wasapi::devices()?);
    Ok(all)
}
pub fn open_input(id: &str, sound: Sound, make: impl FnOnce(Shape) -> InputFn) -> Result<Stream> {
    if id.starts_with(ASIO) { asio::open_input(id, sound, make) } else { wasapi::open_input(id, sound, make) }
}
pub fn open_output(id: &str, sound: Sound, make: impl FnOnce(Shape) -> OutputFn) -> Result<Stream> {
    if id.starts_with(ASIO) { asio::open_output(id, sound, make) } else { wasapi::open_output(id, sound, make) }
}
/// Whether the inputs of a device can be opened again while they're open. An ASIO driver has only one user.
pub fn opens_twice(id: &str) -> bool {
    !id.starts_with(ASIO)
}
/// Calls this whenever devices come or go, until it returns false.
pub fn watch(watcher: Box<dyn Fn() -> bool + Send>) {
    wasapi::watch(watcher);
}
/// Whether any program plays to a virtual output now. It isn't asked here: inserts have the ASIO device.
pub fn is_played(_id: &str) -> bool {
    true
}
/// Where music programs and the mixer meet.
pub fn daw_memory() -> Result<Memory> {
    Memory::create()
}

/// Devices go with this program here, so their volumes do too.
pub fn end_volumes() {}

/// Prepares the calling thread for COM.
fn com() {
    thread_local!(static DONE: () = {
        // fails only if the thread already uses COM another way, which works too
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    });
    DONE.with(|()| ());
}

/// Closes a handle when dropped.
struct Handle(HANDLE);
// Windows' handles belong to the whole program
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Gives the calling thread the priority of Windows' audio threads.
pub fn audio_thread(_period_ns: u64) {
    let mut task = 0;
    let _ = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) };
}

/// Sleeps to within about half a millisecond, instead of Windows' usual 16.
pub fn sleep(time: Duration) {
    thread_local!(static TIMER: Option<Handle> = unsafe {
        CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).ok().map(Handle)
    });
    TIMER.with(|timer| {
        // negative: from now, in 100 ns
        let due = -((time.as_nanos() / 100).max(1) as i64);
        match timer {
            Some(t) if unsafe { SetWaitableTimer(t.0, &due, 0, None, None, false) }.is_ok() => unsafe {
                WaitForSingleObject(t.0, INFINITE);
            },
            _ => std::thread::sleep(time),
        }
    });
}

/// The user's music
pub fn music() -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Music, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: the text is copied before it's given back
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Music, KF_FLAG_DEFAULT, None).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.as_ptr().cast()));
        text.map(Into::into)
    }
}
/// How many bytes the user can still write to the disk with this folder
pub fn free_space(folder: &std::path::Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut free = 0;
    // SAFETY: the number outlives the call
    unsafe { GetDiskFreeSpaceExW(&windows::core::HSTRING::from(folder), Some(&mut free), None, None) }.ok()?;
    Some(free)
}
/// The year, month, day, hour and minute
pub fn local_time() -> [u32; 5] {
    // SAFETY: it only asks
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute].map(u32::from)
}

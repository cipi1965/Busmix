//! Tries a driver, all the way to where it runs.

use crate::{BufferInfo, Callbacks, Checked, Driver, Sample, Time, message};
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::Duration;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// One that nobody sees, as drivers want one. It belongs to the thread that made it, which must look after its messages.
pub struct Window(HWND);

impl Window {
    pub fn new() -> Result<Self, String> {
        // with an apartment of its own, as drivers expect
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let style = WINDOW_EX_STYLE::default();
        let made =
            unsafe { CreateWindowExW(style, w!("STATIC"), w!("Busmix"), WS_POPUP, 0, 0, 0, 0, None, None, None, None) };
        made.map(Self).map_err(|e| e.message())
    }
    pub fn handle(&self) -> *mut c_void {
        self.0.0
    }
    /// Handles what has come in for this thread's windows.
    pub fn messages(&self) {
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// The outputs while a driver is tried: they stay silent. Each half with its size in bytes.
struct Outputs(Vec<([*mut c_void; 2], usize)>);
unsafe impl Send for Outputs {}
static OUTPUTS: Mutex<Outputs> = Mutex::new(Outputs(vec![]));

unsafe extern "C" fn switch(half: i32, _: i32) {
    let outputs = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner());
    outputs.0.iter().for_each(|(halves, size)| unsafe { halves[half as usize & 1].cast::<u8>().write_bytes(0, *size) });
}
unsafe extern "C" fn rate_changed(_: f64) {}
unsafe extern "C" fn answer(selector: i32, value: i32, _: *mut c_void, _: *mut f64) -> i32 {
    match selector {
        message::SELECTOR_SUPPORTED => (value == message::ENGINE_VERSION) as i32,
        message::ENGINE_VERSION => 2,
        _ => 0,
    }
}
unsafe extern "C" fn switch_with_time(time: *mut Time, half: i32, direct: i32) -> *mut Time {
    unsafe { switch(half, direct) };
    time
}
static CALLBACKS: Callbacks = Callbacks { switch, rate_changed, message: answer, switch_with_time };

/// Starts a driver for a moment, silently, with the settings its device has now. A bad one takes the program with it.
pub fn check(id: u128) -> Result<Checked, String> {
    let window = Window::new()?;
    let driver = Driver::new(id)?;
    unsafe { driver.init(window.handle())? };
    let [inputs, outputs] = driver.channels()?;
    if inputs + outputs == 0 {
        return Err("not connected".into());
    }
    // some have none before a program has chosen one
    let rate = match driver.rate() {
        Ok(rate) => rate.round() as u32,
        Err(_) => driver.prefer_rate(48_000)?,
    };
    let size = driver.sizes()?.best;
    let mut channels = BufferInfo::all(inputs, outputs);
    unsafe { driver.create_buffers(&mut channels, size, &CALLBACKS)? };
    let mut silent = vec![];
    for info in &channels {
        let kind = driver.channel(info.input != 0, info.channel as usize)?.kind;
        let sample = Sample::of(kind).ok_or("its kind of samples isn't supported")?;
        if info.input == 0 {
            silent.push((info.halves, size as usize * sample.bytes()));
        }
    }
    for (halves, size) in &silent {
        halves.iter().for_each(|half| unsafe { half.cast::<u8>().write_bytes(0, *size) });
    }
    OUTPUTS.lock().unwrap_or_else(|e| e.into_inner()).0 = silent;
    driver.start()?;
    for _ in 0..10 {
        window.messages();
        std::thread::sleep(Duration::from_millis(10));
    }
    driver.stop();
    OUTPUTS.lock().unwrap_or_else(|e| e.into_inner()).0.clear();
    driver.dispose_buffers();
    Ok(Checked { inputs, outputs, rate })
}

//! An ASIO driver for tests, without a device: what's played to it comes in again one buffer later. `BUSMIX_ASIO` is
//! where Busmix finds it. `LOOPBACK` says what it does wrong, or how it is, in words:
//!
//!     crash     when it's started        hang      when it's connected
//!     absent    isn't connected          reset     wants to be started again every 3 seconds
//!     44100     has only that rate       int24     has whole numbers of 24 bits
#![cfg(windows)]

use busmix_asio::*;
use std::ffi::{c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, E_NOINTERFACE};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::core::{GUID, HRESULT, IUnknown, Interface, implement};

const CHANNELS: usize = 8;

fn is(word: &str) -> bool {
    std::env::var("LOOPBACK").is_ok_and(|v| v.split(' ').any(|w| w == word))
}

struct Channel {
    input: bool,
    channel: usize,
    halves: [Vec<u8>; 2],
}

#[repr(C)]
struct Device {
    table: &'static Vtable<Device>,
    references: u32,
    rate: f64,
    size: usize,
    channels: Vec<Channel>,
    callbacks: Option<Callbacks>,
    thread: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

static TABLE: Vtable<Device> = Vtable {
    query,
    add_ref,
    release,
    init,
    name,
    version,
    error,
    start,
    stop,
    channels,
    latencies,
    buffer_size,
    can_rate,
    rate,
    set_rate,
    clocks,
    set_clock,
    position,
    channel_info,
    create_buffers,
    dispose_buffers,
    panel,
    future,
    output_ready,
};

unsafe fn put(text: &str, to: *mut c_char) {
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr().cast(), to, text.len());
        *to.add(text.len()) = 0;
    }
}
fn kind() -> i32 {
    if is("int24") { 17 } else { 19 }
}

unsafe extern "system" fn query(this: *mut Device, _: *const u128, to: *mut *mut c_void) -> i32 {
    unsafe {
        add_ref(this);
        *to = this.cast();
    }
    0
}
unsafe extern "system" fn add_ref(this: *mut Device) -> u32 {
    let this = unsafe { &mut *this };
    this.references += 1;
    this.references
}
unsafe extern "system" fn release(this: *mut Device) -> u32 {
    unsafe {
        (*this).references -= 1;
        let left = (*this).references;
        if left == 0 {
            stop(this);
            drop(Box::from_raw(this));
        }
        left
    }
}
unsafe extern "system" fn init(_: *mut Device, window: *mut c_void) -> i32 {
    while is("hang") {
        std::thread::sleep(Duration::from_secs(1));
    }
    (!is("absent") && !window.is_null()) as i32
}
unsafe extern "system" fn name(_: *mut Device, to: *mut c_char) {
    unsafe { put("Loopback", to) };
}
unsafe extern "system" fn version(_: *mut Device) -> i32 {
    1
}
unsafe extern "system" fn error(_: *mut Device, to: *mut c_char) {
    unsafe { put("no loopback", to) };
}
unsafe extern "system" fn start(this: *mut Device) -> i32 {
    if is("crash") {
        unsafe { std::ptr::null_mut::<u8>().write_volatile(1) };
    }
    let this = unsafe { &mut *this };
    let Some(callbacks) = this.callbacks else { return INVALID_MODE };
    let stop = Arc::new(AtomicBool::new(false));
    let (stopped, size, rate) = (stop.clone(), this.size, this.rate);
    // each input and the output that comes back in it, in both halves
    let half = |input: bool, c: usize, h: usize| {
        let found = this.channels.iter().find(|x| x.input == input && x.channel == c);
        found.map(|x| x.halves[h].as_ptr() as usize)
    };
    let pairs: Vec<_> = (0..CHANNELS)
        .flat_map(|c| [0, 1].map(|h| (h, half(true, c, h), half(false, c, 1 - h))))
        .filter_map(|(h, input, output)| Some((h, input?, output?)))
        .collect();
    let bytes = this.channels.first().map_or(0, |c| c.halves[0].len());
    let thread = std::thread::spawn(move || {
        let started = Instant::now();
        let mut blocks = 0u64;
        while !stopped.load(Acquire) {
            let due = Duration::from_secs_f64(blocks as f64 * size as f64 / rate);
            if started.elapsed() < due {
                // to within half a millisecond
                std::thread::sleep(Duration::from_micros(500));
                continue;
            }
            let half = (blocks % 2) as usize;
            for (_, input, output) in pairs.iter().filter(|p| p.0 == half) {
                unsafe { std::ptr::copy_nonoverlapping(*output as *const u8, *input as *mut u8, bytes) };
            }
            unsafe { (callbacks.switch)(half as i32, 1) };
            blocks += 1;
            if is("reset") && started.elapsed() > Duration::from_secs(3) {
                let null = std::ptr::null_mut();
                unsafe { (callbacks.message)(message::RESET_REQUEST, 0, null, null.cast()) };
            }
        }
    });
    this.thread = Some((stop, thread));
    OK
}
unsafe extern "system" fn stop(this: *mut Device) -> i32 {
    if let Some((stop, thread)) = unsafe { &mut *this }.thread.take() {
        stop.store(true, Release);
        let _ = thread.join();
    }
    OK
}
unsafe extern "system" fn channels(_: *mut Device, inputs: *mut i32, outputs: *mut i32) -> i32 {
    unsafe { (*inputs, *outputs) = (CHANNELS as i32, CHANNELS as i32) };
    OK
}
unsafe extern "system" fn latencies(this: *mut Device, input: *mut i32, output: *mut i32) -> i32 {
    let size = unsafe { &*this }.size as i32;
    unsafe { (*input, *output) = (size, size) };
    OK
}
unsafe extern "system" fn buffer_size(
    _: *mut Device,
    least: *mut i32,
    most: *mut i32,
    best: *mut i32,
    step: *mut i32,
) -> i32 {
    unsafe { (*least, *most, *best, *step) = (64, 8192, 480, 16) };
    OK
}
unsafe extern "system" fn can_rate(_: *mut Device, rate: f64) -> i32 {
    if rate == 44_100.0 || !is("44100") { OK } else { NO_CLOCK }
}
unsafe extern "system" fn rate(this: *mut Device, to: *mut f64) -> i32 {
    unsafe { *to = if is("44100") { 44_100.0 } else { (*this).rate } };
    OK
}
unsafe extern "system" fn set_rate(this: *mut Device, rate: f64) -> i32 {
    unsafe { (*this).rate = rate };
    OK
}
unsafe extern "system" fn clocks(_: *mut Device, _: *mut ClockSource, count: *mut i32) -> i32 {
    unsafe { *count = 0 };
    OK
}
unsafe extern "system" fn set_clock(_: *mut Device, _: i32) -> i32 {
    OK
}
unsafe extern "system" fn position(_: *mut Device, _: *mut Long, _: *mut Long) -> i32 {
    NOT_ADVANCING
}
unsafe extern "system" fn channel_info(_: *mut Device, info: *mut ChannelInfo) -> i32 {
    unsafe {
        (*info).kind = kind();
        put("Loop", (&raw mut (*info).name).cast());
    }
    OK
}
unsafe extern "system" fn create_buffers(
    this: *mut Device,
    infos: *mut BufferInfo,
    count: i32,
    size: i32,
    callbacks: *const Callbacks,
) -> i32 {
    let this = unsafe { &mut *this };
    let bytes = size as usize * if is("int24") { 3 } else { 4 };
    this.channels.clear();
    for info in unsafe { std::slice::from_raw_parts_mut(infos, count as usize) } {
        let mut halves = [vec![0u8; bytes], vec![0u8; bytes]];
        info.halves = halves.each_mut().map(|h| h.as_mut_ptr().cast());
        this.channels.push(Channel { input: info.input != 0, channel: info.channel as usize, halves });
    }
    this.size = size as usize;
    this.callbacks = Some(unsafe { *callbacks });
    OK
}
unsafe extern "system" fn dispose_buffers(this: *mut Device) -> i32 {
    unsafe {
        stop(this);
        (*this).channels.clear();
        (*this).callbacks = None;
    }
    OK
}
unsafe extern "system" fn panel(_: *mut Device) -> i32 {
    OK
}
unsafe extern "system" fn future(_: *mut Device, _: i32, _: *mut c_void) -> i32 {
    INVALID_PARAMETER
}
unsafe extern "system" fn output_ready(_: *mut Device) -> i32 {
    NOT_PRESENT
}

#[implement(IClassFactory)]
struct Factory;
impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, _: Option<&IUnknown>, _: *const GUID, to: *mut *mut c_void) -> windows::core::Result<()> {
        let rate = if is("44100") { 44_100.0 } else { 48_000.0 };
        let new =
            Device { table: &TABLE, references: 1, rate, size: 0, channels: vec![], callbacks: None, thread: None };
        unsafe { *to = Box::into_raw(Box::new(new)).cast() };
        Ok(())
    }
    fn LockServer(&self, _: windows::Win32::Foundation::BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(class: *const GUID, id: *const GUID, to: *mut *mut c_void) -> HRESULT {
    unsafe {
        if *class != GUID::from_u128(LOOPBACK) {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        if *id != IClassFactory::IID {
            return E_NOINTERFACE;
        }
        let factory: IClassFactory = Factory.into();
        *to = factory.into_raw();
    }
    HRESULT(0)
}

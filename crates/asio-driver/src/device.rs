//! The device as a program sees it. It calls all of this from one thread, except where it says otherwise.

use crate::running::{Buffers, Live};
use busmix_asio::*;
use busmix_daw_link::{Client, Memory, Name, PERIODS};
use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use windows::Win32::Globalization::{CP_ACP, WideCharToMultiByte};

/// kind of samples: 32 bit floating point
const FLOAT: i32 = 19;
/// Sizes go up in steps of this
const STEP: i32 = 32;

static DEVICES: AtomicU32 = AtomicU32::new(0);

/// Whether a program still has any.
pub fn any() -> bool {
    DEVICES.load(Acquire) > 0
}

#[derive(Default)]
struct State {
    client: Option<Arc<Client>>,
    error: String,
    buffers: Option<Arc<Buffers>>,
    thread: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

#[repr(C)]
pub struct Device {
    table: &'static Vtable<Device>,
    references: AtomicU32,
    /// Never held while the program is called or waited for
    state: Mutex<State>,
    live: Arc<Live>,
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

pub fn create() -> *mut Device {
    DEVICES.fetch_add(1, AcqRel);
    Box::into_raw(Box::new(Device {
        table: &TABLE,
        references: AtomicU32::new(1),
        state: Mutex::default(),
        live: Arc::default(),
    }))
}

/// Text in the system's own characters, with a zero at the end.
unsafe fn put(text: &str, to: *mut c_char, room: usize) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut bytes = vec![0u8; 4 * wide.len()];
    let length = unsafe { WideCharToMultiByte(CP_ACP, 0, &wide, Some(&mut bytes), None, None) };
    let length = (length.max(0) as usize).min(room - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), to, length);
        *to.add(length) = 0;
    }
}

/// The strip's name is cut off if it's long, but not the number.
fn label(name: &Name) -> String {
    const ROOM: usize = 31;
    let number = format!(" {}", name.number);
    let strip: String = name.strip.chars().take(ROOM - number.len()).collect();
    format!("{}{number}", strip.trim_end())
}

impl Device {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn client(&self) -> Option<Arc<Client>> {
        let mut state = self.lock();
        // what the mixer offers now counts once nothing runs with what it offered before
        if state.buffers.is_none() && state.client.as_ref().is_some_and(|c| c.is_outdated()) {
            let memory = Memory::open().map(Arc::new);
            if let Ok(client) = memory.and_then(Client::new) {
                state.client = Some(Arc::new(client));
            }
        }
        state.client.clone()
    }
    fn halt(&self) {
        let thread = self.lock().thread.take();
        if let Some((stop, thread)) = thread {
            stop.store(true, Release);
            // a program that stops from within its own callback can't be waited for
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
    fn dispose(&self) -> bool {
        self.halt();
        self.lock().buffers.take().is_some()
    }
}

unsafe extern "system" fn query(this: *mut Device, id: *const u128, to: *mut *mut c_void) -> i32 {
    use windows::core::{GUID, IUnknown, Interface};
    let id = unsafe { *id.cast::<GUID>() };
    if id == GUID::from_u128(BUSMIX) || id == IUnknown::IID {
        unsafe {
            add_ref(this);
            *to = this.cast();
        }
        return 0;
    }
    unsafe { *to = std::ptr::null_mut() };
    windows::Win32::Foundation::E_NOINTERFACE.0
}
unsafe extern "system" fn add_ref(this: *mut Device) -> u32 {
    unsafe { &*this }.references.fetch_add(1, AcqRel) + 1
}
unsafe extern "system" fn release(this: *mut Device) -> u32 {
    let left = unsafe { &*this }.references.fetch_sub(1, AcqRel) - 1;
    if left == 0 {
        let device = unsafe { Box::from_raw(this) };
        device.dispose();
        drop(device);
        DEVICES.fetch_sub(1, AcqRel);
    }
    left
}

unsafe extern "system" fn init(this: *mut Device, _window: *mut c_void) -> i32 {
    let this = unsafe { &*this };
    if this.client().is_some() {
        return 1;
    }
    // nobody has created it
    let memory = Memory::open().map_err(|_| "Busmix isn't running: start it first".to_owned());
    let client = memory.and_then(|m| Client::new(Arc::new(m)));
    let mut state = this.lock();
    match client {
        Ok(client) => {
            state.client = Some(Arc::new(client));
            1
        }
        Err(e) => {
            state.error = e;
            0
        }
    }
}
unsafe extern "system" fn name(_: *mut Device, to: *mut c_char) {
    unsafe { put("Busmix", to, 32) };
}
unsafe extern "system" fn version(_: *mut Device) -> i32 {
    1
}
unsafe extern "system" fn error(this: *mut Device, to: *mut c_char) {
    unsafe { put(&(*this).lock().error, to, 124) };
}

unsafe extern "system" fn start(this: *mut Device) -> i32 {
    let this = unsafe { &*this };
    this.halt();
    let mut state = this.lock();
    let (Some(client), Some(buffers)) = (state.client.clone(), state.buffers.clone()) else { return INVALID_MODE };
    let stop = Arc::new(AtomicBool::new(false));
    // One that says when its outputs are ready has tried that by now. Before, it may have asked how long the delay is.
    let spare = !this.live.tells.load(Relaxed);
    let news = this.live.spare.swap(spare, Relaxed) != spare;
    let Ok(period) = client.start(buffers.size, spare) else { return INVALID_MODE };
    this.live.begin(period, buffers.clone());
    let run = {
        let (live, stop) = (this.live.clone(), stop.clone());
        move || crate::running::run(&client, &buffers, &live, &stop, news)
    };
    match std::thread::Builder::new().name("busmix-asio".into()).spawn(run) {
        Ok(thread) => {
            state.thread = Some((stop, thread));
            OK
        }
        Err(_) => HARDWARE_MALFUNCTION,
    }
}
unsafe extern "system" fn stop(this: *mut Device) -> i32 {
    unsafe { &*this }.halt();
    OK
}

unsafe extern "system" fn channels(this: *mut Device, inputs: *mut i32, outputs: *mut i32) -> i32 {
    let Some(client) = unsafe { &*this }.client() else { return NOT_PRESENT };
    unsafe {
        *inputs = client.table().inputs.len() as i32;
        *outputs = client.table().outputs.len() as i32;
    }
    OK
}
unsafe extern "system" fn latencies(this: *mut Device, input: *mut i32, output: *mut i32) -> i32 {
    let this = unsafe { &*this };
    let Some(client) = this.client() else { return NOT_PRESENT };
    let size = this.lock().buffers.as_ref().map_or_else(|| best(&client) as usize, |b| b.size);
    unsafe {
        *input = size as i32;
        // counted from when the program gets a period, which is `size` after its start. Programs add both to know how late
        // what they play comes back.
        *output = (client.delay(size, this.live.spare.load(Relaxed)) - size as u64) as i32;
    }
    OK
}
/// The mixer's own block, as that has the least delay.
fn best(client: &Client) -> i32 {
    let block = client.block() as i32;
    let block = if block > 0 { block } else { 480 };
    ((block + STEP - 1) / STEP * STEP).clamp(*PERIODS.start() as i32, *PERIODS.end() as i32)
}
unsafe extern "system" fn buffer_size(
    this: *mut Device,
    least: *mut i32,
    most: *mut i32,
    best_: *mut i32,
    step: *mut i32,
) -> i32 {
    let Some(client) = unsafe { &*this }.client() else { return NOT_PRESENT };
    unsafe {
        *least = *PERIODS.start() as i32;
        *most = *PERIODS.end() as i32;
        *best_ = best(&client);
        *step = STEP;
    }
    OK
}

unsafe extern "system" fn can_rate(this: *mut Device, rate: f64) -> i32 {
    let client = unsafe { &*this }.client();
    client.map_or(NOT_PRESENT, |c| if rate == c.table().rate as f64 { OK } else { NO_CLOCK })
}
unsafe extern "system" fn rate(this: *mut Device, to: *mut f64) -> i32 {
    let Some(client) = unsafe { &*this }.client() else { return NOT_PRESENT };
    unsafe { *to = client.table().rate as f64 };
    OK
}
unsafe extern "system" fn set_rate(this: *mut Device, rate: f64) -> i32 {
    unsafe { can_rate(this, rate) }
}
unsafe extern "system" fn clocks(_: *mut Device, to: *mut ClockSource, count: *mut i32) -> i32 {
    unsafe {
        if to.is_null() || *count < 1 {
            return INVALID_PARAMETER;
        }
        *to = ClockSource { index: 0, channel: -1, group: -1, current: 1, name: [0; 32] };
        put("Busmix", (&raw mut (*to).name).cast(), 32);
        *count = 1;
    }
    OK
}
unsafe extern "system" fn set_clock(_: *mut Device, index: i32) -> i32 {
    if index == 0 { OK } else { INVALID_PARAMETER }
}
/// Programs may call this from the callback.
unsafe extern "system" fn position(this: *mut Device, samples: *mut Long, time: *mut Long) -> i32 {
    let live = &unsafe { &*this }.live;
    unsafe {
        if !samples.is_null() {
            *samples = live.position.load(Relaxed).into();
        }
        if !time.is_null() {
            *time = live.time.load(Relaxed).into();
        }
    }
    OK
}

unsafe extern "system" fn channel_info(this: *mut Device, info: *mut ChannelInfo) -> i32 {
    let this = unsafe { &*this };
    let Some(client) = this.client() else { return NOT_PRESENT };
    let input = unsafe { (*info).input } != 0;
    let names = if input { &client.table().inputs } else { &client.table().outputs };
    let channel = unsafe { (*info).channel } as usize;
    let Some(name) = names.get(channel) else { return INVALID_PARAMETER };
    let used = this.lock().buffers.as_ref().is_some_and(|b| b.has(input, channel));
    unsafe {
        (*info).active = used as i32;
        // each strip is one
        (*info).group = names[..=channel].iter().filter(|n| n.number == 1).count() as i32 - 1;
        (*info).kind = FLOAT;
        put(&label(name), (&raw mut (*info).name).cast(), 32);
    }
    OK
}

unsafe extern "system" fn create_buffers(
    this: *mut Device,
    channels: *mut BufferInfo,
    count: i32,
    size: i32,
    callbacks: *const Callbacks,
) -> i32 {
    let this = unsafe { &*this };
    if channels.is_null() || callbacks.is_null() || count < 0 {
        return INVALID_PARAMETER;
    }
    this.dispose();
    let Some(client) = this.client() else { return NOT_PRESENT };
    if !PERIODS.contains(&(size as usize)) {
        return INVALID_MODE;
    }
    let channels = unsafe { std::slice::from_raw_parts_mut(channels, count as usize) };
    let callbacks = unsafe { *callbacks };
    let Some(buffers) = Buffers::new(client.table(), channels, size as usize, callbacks) else { return INVALID_MODE };
    this.lock().buffers = Some(Arc::new(buffers));
    OK
}
unsafe extern "system" fn dispose_buffers(this: *mut Device) -> i32 {
    if unsafe { &*this }.dispose() { OK } else { INVALID_MODE }
}
/// All settings are in the mixer.
unsafe extern "system" fn panel(_: *mut Device) -> i32 {
    NOT_PRESENT
}
unsafe extern "system" fn future(_: *mut Device, selector: i32, _: *mut c_void) -> i32 {
    if selector == CAN_TIME_INFO { SUCCESS } else { INVALID_PARAMETER }
}
/// Programs call this from any thread. Those that do have less delay.
unsafe extern "system" fn output_ready(this: *mut Device) -> i32 {
    unsafe { &*this }.live.outputs_are_ready();
    OK
}

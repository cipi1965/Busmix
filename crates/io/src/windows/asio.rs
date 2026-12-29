//! ASIO devices. A driver runs in this program, so it's first tried in another one. It has one instance with one set of
//! callbacks, which its input and its output share, and there's only one driver at a time.

use crate::catalog::{Refused, try_out};
use crate::stream::{Activity, Backend, InputFn, OutputFn, Shape, Stream, scratch};
use crate::{ASIO, Device, Result, Sound, TRYING};
use busmix_asio::{BUSMIX, BufferInfo, Callbacks, Checked, Driver, Sample, Time, Window, installed, message};
use busmix_engine::{Frame, MAX_BLOCK, now_ns};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT};

const PATIENCE: Duration = Duration::from_secs(10);
/// One that isn't connected is tried again after this
const AGAIN: Duration = Duration::from_secs(10);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Known {
    Trying,
    Works(Checked),
    /// Never again: it stays like that until this program is started again
    Crashed,
    Failed(String, Instant),
}
/// By class
static KNOWN: Mutex<Option<HashMap<u128, Known>>> = Mutex::new(None);

fn learn(class: u128, known: Known) {
    lock(&KNOWN).get_or_insert_default().insert(class, known);
}

fn class(id: &str) -> Option<u128> {
    u128::from_str_radix(id.strip_prefix(ASIO)?, 16).ok()
}

/// All that are installed, whether they work or not.
pub fn devices() -> Vec<Device> {
    let known = lock(&KNOWN);
    let device = |entry: busmix_asio::Entry| {
        let state = known.as_ref().and_then(|k| k.get(&entry.id));
        let (checked, problem) = match state {
            None => (None, Some("not tried yet".into())),
            Some(Known::Trying) => (None, Some(TRYING.into())),
            Some(Known::Works(checked)) => (Some(*checked), None),
            Some(Known::Crashed) => (None, Some("crashed when tried".into())),
            Some(Known::Failed(why, _)) => (None, Some(why.clone())),
        };
        let checked = checked.unwrap_or(Checked { inputs: 0, outputs: 0, rate: 0 });
        Device {
            id: format!("{ASIO}{:032x}", entry.id),
            name: entry.name,
            inputs: checked.inputs as u32,
            outputs: checked.outputs as u32,
            stereo_inputs: [0, 1],
            stereo_outputs: [0, 1],
            rate: checked.rate,
            default_input: false,
            default_output: false,
            own: false,
            built_in: false,
            problem,
        }
    };
    installed().into_iter().map(device).collect()
}

/// Finds out in the background whether a device works, unless that's known. Its own driver never runs here before that.
pub fn try_device(id: &str) {
    let Some(class) = class(id) else { return };
    {
        let mut known = lock(&KNOWN);
        let known = known.get_or_insert_default();
        let due = match known.get(&class) {
            None => true,
            Some(Known::Failed(_, when)) => when.elapsed() > AGAIN,
            Some(_) => false,
        };
        if !due {
            return;
        }
        known.insert(class, Known::Trying);
    }
    std::thread::spawn(move || {
        // several may be for the same device
        static ONE: Mutex<()> = Mutex::new(());
        let _one = lock(&ONE);
        learn(
            class,
            match try_out(&["--asio", &format!("{class:032x}")], PATIENCE) {
                Ok(text) => match toml::from_str(&text) {
                    Ok(checked) => Known::Works(checked),
                    Err(e) => Known::Failed(e.to_string(), Instant::now()),
                },
                Err(Refused::Crashed) => Known::Crashed,
                Err(Refused::NoAnswer) => Known::Failed("didn't answer when tried".into(), Instant::now()),
                Err(Refused::Because(why)) => Known::Failed(why, Instant::now()),
            },
        );
    });
}
pub fn try_devices() {
    installed().iter().for_each(|e| try_device(&format!("{ASIO}{:032x}", e.id)));
}

/// What the callbacks work with. They have no way to tell which driver they're for.
struct Active {
    driver: ManuallyDrop<Driver>,
    /// The driver wants to know when the outputs are ready
    tells: bool,
    channels: Vec<(BufferInfo, Sample)>,
    size: usize,
    /// From a callback until its outputs are heard, in nanoseconds. 0 if the driver doesn't say.
    ahead: f64,
    input: Option<(Shape, InputFn, Arc<Activity>)>,
    output: Option<(Shape, OutputFn, Arc<Activity>)>,
    block: Box<[Frame]>,
}
// the driver's buffers are there as long as this is
unsafe impl Send for Active {}

/// Held only for moments outside the callback
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
/// The driver wants to be started again
static RESET: AtomicBool = AtomicBool::new(false);
static RATE: AtomicU32 = AtomicU32::new(0);
/// Times it said that audio was lost
static LOST: AtomicU64 = AtomicU64::new(0);

/// A channel's samples in the frames of a block with so many pairs
fn places(block: &mut [Frame], pairs: usize, channel: usize) -> impl Iterator<Item = &mut f32> {
    block.iter_mut().skip(channel / 2).step_by(pairs).map(move |f| &mut f[channel % 2])
}

impl Active {
    fn run(&mut self, half: usize) {
        let now = now_ns();
        let lost = LOST.swap(0, Relaxed);
        let activities = [self.input.as_ref().map(|i| &i.2), self.output.as_ref().map(|o| &o.2)];
        for activity in activities.into_iter().flatten() {
            activity.lost.fetch_add(lost, Relaxed);
        }
        let mut done = 0;
        while done < self.size {
            let count = (self.size - done).min(MAX_BLOCK);
            let at = |info: &BufferInfo, sample: &Sample| {
                let start = { info.halves }[half].cast::<u8>();
                unsafe { start.add(done * sample.bytes()) }.cast::<c_void>()
            };
            // first what comes in, so that it goes out again at once
            if let Some((shape, f, activity)) = &mut self.input {
                let pairs = shape.pairs();
                let block = &mut self.block[..count * pairs];
                block.fill([0.0; 2]);
                for (info, sample) in self.channels.iter().filter(|(i, _)| i.input != 0) {
                    let to = places(block, pairs, info.channel as usize).map(|to| |s| *to = s);
                    unsafe { sample.read(at(info, sample), to) };
                }
                activity.input(block, pairs);
                f(block, now);
            }
            let mut pairs = 0;
            if let Some((shape, f, activity)) = &mut self.output {
                pairs = shape.pairs();
                f(&mut self.block[..count * pairs], now);
                activity.output(count);
            }
            for (info, sample) in self.channels.iter().filter(|(i, _)| i.input == 0) {
                let to = at(info, sample);
                if pairs == 0 {
                    unsafe { sample.write(to, std::iter::repeat_n(0.0, count)) };
                } else {
                    let from = places(&mut self.block[..count * pairs], pairs, info.channel as usize);
                    unsafe { sample.write(to, from.map(|s| *s)) };
                }
            }
            done += count;
        }
        if let Some((_, _, activity)) = &self.output {
            activity.heard_in(self.ahead);
        }
        if self.tells {
            self.driver.output_ready();
        }
    }
}

unsafe extern "C" fn switch(half: i32, _: i32) {
    if let Some(active) = &mut *lock(&ACTIVE) {
        active.run(half as usize & 1);
    }
}
unsafe extern "C" fn switch_with_time(time: *mut Time, half: i32, direct: i32) -> *mut Time {
    unsafe { switch(half, direct) };
    time
}
unsafe extern "C" fn rate_changed(rate: f64) {
    // some say so whenever they start
    if rate.round() as u32 != RATE.load(Relaxed) {
        RESET.store(true, Release);
    }
}
unsafe extern "C" fn answer(selector: i32, value: i32, _: *mut c_void, _: *mut f64) -> i32 {
    use message::*;
    const KNOWN: [i32; 6] =
        [ENGINE_VERSION, RESET_REQUEST, BUFFER_SIZE_CHANGE, RESYNC_REQUEST, LATENCIES_CHANGED, OVERLOAD];
    match selector {
        SELECTOR_SUPPORTED => KNOWN.contains(&value) as i32,
        ENGINE_VERSION => 2,
        RESET_REQUEST | BUFFER_SIZE_CHANGE => {
            RESET.store(true, Release);
            1
        }
        RESYNC_REQUEST | OVERLOAD => {
            LOST.fetch_add(1, Relaxed);
            1
        }
        LATENCIES_CHANGED => 1,
        _ => 0,
    }
}
static CALLBACKS: Callbacks = Callbacks { switch, rate_changed, message: answer, switch_with_time };

enum Order {
    Panel,
    Stop,
}

/// What a running driver has.
#[derive(Clone, Copy)]
struct Runs {
    /// Of its inputs and outputs, if there are any
    shapes: [Option<Shape>; 2],
    /// Frames in each block, and the fewest and most there can be
    blocks: [u32; 3],
}

/// A driver that runs, on a thread of its own that does everything but the callbacks.
struct Instance {
    class: u128,
    name: String,
    runs: Runs,
    orders: Sender<Order>,
    wake: Arc<super::Handle>,
    thread: Option<JoinHandle<()>>,
}

static OPEN: Mutex<Weak<Instance>> = Mutex::new(Weak::new());
/// Also after the last user is gone, while the maker's window is still open
static RUNNING: AtomicBool = AtomicBool::new(false);

impl Instance {
    fn order(&self, order: Order) {
        let _ = self.orders.send(order);
        let _ = unsafe { SetEvent(self.wake.0) };
    }

    /// The one that runs, or a new one.
    fn get(class: u128, sound: Sound) -> Result<Arc<Self>> {
        let mut open = lock(&OPEN);
        if let Some(there) = open.upgrade() {
            if there.class != class {
                return Err(format!("only one ASIO device can be used at a time, and that's {} now", there.name));
            }
            return if RESET.load(Acquire) { Err("it's being started again".into()) } else { Ok(there) };
        }
        if RUNNING.swap(true, AcqRel) {
            return Err("the settings window of the last ASIO device is still open".into());
        }
        let started = Self::start(class, sound).inspect_err(|_| RUNNING.store(false, Release));
        // whatever it is, the driver is tried in the other program before it runs here again
        let started = started.inspect_err(|e| learn(class, Known::Failed(e.clone(), Instant::now())))?;
        let started = Arc::new(started);
        *open = Arc::downgrade(&started);
        Ok(started)
    }

    fn start(class: u128, sound: Sound) -> Result<Self> {
        let known = matches!(lock(&KNOWN).as_ref().and_then(|k| k.get(&class)), Some(Known::Works(_)));
        if !known || class == BUSMIX {
            return Err("not tried yet".into());
        }
        let name = installed().into_iter().find(|e| e.id == class).ok_or("its driver isn't installed")?.name;
        let wake = unsafe { CreateEventW(None, false, false, None) }.map_err(super::at("CreateEvent"))?;
        let wake = Arc::new(super::Handle(wake));
        let (orders, received) = channel();
        let (send_runs, runs) = channel();
        let woken = wake.clone();
        let thread = std::thread::Builder::new().name("asio".into()).spawn(move || {
            if let Err(e) = run(class, sound, &woken, &received, &send_runs) {
                let _ = send_runs.send(Err(e));
            } else {
                RUNNING.store(false, Release);
            }
        });
        let thread = thread.map_err(|e| e.to_string())?;
        let runs = runs.recv().unwrap_or(Err("the driver stopped working".into()));
        let runs = match runs {
            Ok(runs) => runs,
            Err(e) => {
                let _ = thread.join();
                return Err(e);
            }
        };
        Ok(Self { class, name, runs, orders, wake, thread: Some(thread) })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.order(Order::Stop);
        let Some(thread) = self.thread.take() else { return };
        // the maker's window may keep it busy: it ends when that's closed
        let started = Instant::now();
        while !thread.is_finished() && started.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// Runs a driver until it's told to stop.
fn run(
    class: u128,
    sound: Sound,
    wake: &super::Handle,
    orders: &Receiver<Order>,
    started: &Sender<Result<Runs>>,
) -> Result<()> {
    let window = Window::new()?;
    let driver = Driver::new(class)?;
    unsafe { driver.init(window.handle())? };
    let count = driver.channels()?.map(|c| c.min(Shape::MOST));
    // with another one, the sound is resampled
    let rate = driver.prefer_rate(sound.rate)?;
    RATE.store(rate, Relaxed);
    let sizes = driver.sizes()?;
    let mut size = sizes.nearest(sound.frames_at(rate) as i32);
    let mut infos = BufferInfo::all(count[0], count[1]);
    unsafe {
        if driver.create_buffers(&mut infos, size, &CALLBACKS).is_err() {
            // some allow only this one, whatever they say
            size = sizes.best;
            driver.create_buffers(&mut infos, size, &CALLBACKS)?;
        }
    }
    let with_kind = |info: BufferInfo| {
        let kind = driver.channel(info.input != 0, info.channel as usize)?.kind;
        Ok((info, Sample::of(kind).ok_or("its kind of samples isn't supported")?))
    };
    let channels = infos.into_iter().map(with_kind).collect::<Result<Vec<_>>>()?;
    for (info, sample) in channels.iter().filter(|(i, _)| i.input == 0) {
        for half in { info.halves } {
            unsafe { sample.write(half, std::iter::repeat_n(0.0, size as usize)) };
        }
    }
    let shapes = count.map(|c| (c > 0).then(|| Shape::new(rate, c)));
    let most = shapes.iter().flatten().map(|s| s.pairs()).max().ok_or("not connected")?;
    let ahead = driver.latencies().map_or(0.0, |[_, output]| output.max(0) as f64 / rate as f64 * 1e9);
    // it's gone before the driver is
    let alias = unsafe { driver.alias() };
    let tells = driver.output_ready();
    let (frames, block) = (size as usize, scratch(most));
    let active = Active { driver: alias, tells, channels, size: frames, ahead, input: None, output: None, block };
    *lock(&ACTIVE) = Some(active);
    // what it said so far was about how it was before
    RESET.store(false, Release);
    LOST.store(0, Relaxed);
    let end = |driver: &Driver| {
        driver.stop();
        let active = lock(&ACTIVE).take();
        drop(active);
        driver.dispose_buffers();
    };
    if let Err(e) = driver.start() {
        end(&driver);
        return Err(e);
    }
    let blocks = [size, sizes.least.min(size), sizes.most.max(size)].map(|b| b as u32);
    let _ = started.send(Ok(Runs { shapes, blocks }));
    loop {
        window.messages();
        match orders.try_recv() {
            Ok(Order::Panel) => driver.panel(),
            Ok(Order::Stop) => break,
            Err(_) => unsafe {
                MsgWaitForMultipleObjectsEx(Some(&[wake.0]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            },
        }
    }
    end(&driver);
    Ok(())
}

/// An input or output of the driver that runs.
struct Side {
    instance: Arc<Instance>,
    input: bool,
}

impl Backend for Side {
    fn failure(&mut self) -> Option<String> {
        if self.instance.thread.as_ref().is_none_or(|t| t.is_finished()) {
            return Some("the driver stopped working".into());
        }
        RESET.load(Acquire).then(|| "the driver's settings changed".into())
    }
}
impl Drop for Side {
    fn drop(&mut self) {
        let (mut input, mut output) = (None, None);
        if let Some(active) = &mut *lock(&ACTIVE) {
            if self.input {
                input = active.input.take();
            } else {
                output = active.output.take();
            }
        }
        // freed without keeping the callback waiting
        drop((input, output));
    }
}

fn open<F>(
    id: &str,
    input: bool,
    sound: Sound,
    make: impl FnOnce(Shape) -> F,
    attach: impl FnOnce(&mut Active, (Shape, F, Arc<Activity>)),
) -> Result<Stream> {
    let instance = Instance::get(class(id).ok_or("not connected")?, sound)?;
    let missing = if input { "the device has no inputs" } else { "the device has no outputs" };
    let shape = instance.runs.shapes[!input as usize].ok_or(missing)?;
    let [block, least, most] = instance.runs.blocks;
    let activity = Arc::new(Activity::default());
    let side = Side { instance, input };
    let all = (shape, make(shape), activity.clone());
    attach(lock(&ACTIVE).as_mut().ok_or("the driver stopped working")?, all);
    Ok(Stream::new(shape, activity, Box::new(side)).blocks(block, least, most))
}

pub fn open_input(id: &str, sound: Sound, make: impl FnOnce(Shape) -> InputFn) -> Result<Stream> {
    open(id, true, sound, make, |active, side| active.input = Some(side))
}
pub fn open_output(id: &str, sound: Sound, make: impl FnOnce(Shape) -> OutputFn) -> Result<Stream> {
    open(id, false, sound, make, |active, side| active.output = Some(side))
}

/// Shows the maker's own settings for the device that's in use.
pub fn show_panel(id: &str) -> Result<()> {
    // it's held while a driver starts
    let open = OPEN.try_lock().ok().and_then(|o| o.upgrade()).filter(|i| Some(i.class) == class(id));
    open.ok_or("the device isn't open")?.order(Order::Panel);
    Ok(())
}

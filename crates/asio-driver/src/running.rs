//! The thread that runs a program's callback at the mixer's pace.

use busmix_asio::{BufferInfo, Callbacks, TIME_VALID, Time, message};
use busmix_daw_link::{Client, Period, Table};
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Media::timeGetTime;
use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
use windows::core::w;

/// Without anything new for this long, the mixer is gone. Its blocks are shorter.
const GONE: Duration = Duration::from_millis(250);

/// The time as programs know it, in nanoseconds.
fn now() -> u64 {
    unsafe { timeGetTime() as u64 * 1_000_000 }
}

struct Channel {
    input: bool,
    channel: usize,
    /// Both halves, one after the other. The program uses one while we use the other.
    samples: Box<[UnsafeCell<f32>]>,
}

pub struct Buffers {
    pub size: usize,
    channels: Vec<Channel>,
    /// How many the program can play to
    outputs: usize,
    rate: f64,
    callbacks: Callbacks,
    with_time: bool,
}
unsafe impl Send for Buffers {}
unsafe impl Sync for Buffers {}

impl Buffers {
    /// None if a channel isn't there.
    pub fn new(table: &Table, wanted: &mut [BufferInfo], size: usize, callbacks: Callbacks) -> Option<Self> {
        let mut channels = vec![];
        for info in wanted {
            let (input, channel) = (info.input != 0, info.channel as usize);
            let there = if input { table.inputs.len() } else { table.outputs.len() };
            if channel >= there {
                return None;
            }
            let samples: Box<[UnsafeCell<f32>]> = (0..2 * size).map(|_| UnsafeCell::new(0.0)).collect();
            info.halves = [0, size].map(|at| samples[at].get().cast());
            channels.push(Channel { input, channel, samples });
        }
        let ask = callbacks.message;
        let with_time = unsafe { ask(message::SUPPORTS_TIME_INFO, 0, std::ptr::null_mut(), std::ptr::null_mut()) } == 1;
        Some(Self { size, channels, outputs: table.outputs.len(), rate: table.rate as f64, callbacks, with_time })
    }
    pub fn has(&self, input: bool, channel: usize) -> bool {
        self.channels.iter().any(|c| c.input == input && c.channel == channel)
    }
    fn half(&self, channel: &Channel, half: usize) -> impl Iterator<Item = *mut f32> {
        let start = channel.samples[half * self.size].get();
        (0..self.size).map(move |i| unsafe { start.add(i) })
    }

    fn record(&self, half: usize, period: Option<&Period>) {
        for channel in self.channels.iter().filter(|c| c.input) {
            let samples = self.half(channel, half);
            match period {
                Some(period) => period.read(channel.channel, samples.map(|to| move |s| unsafe { *to = s })),
                None => samples.for_each(|to| unsafe { *to = 0.0 }),
            }
        }
    }
    fn play(&self, half: usize, period: &Period) {
        for output in 0..self.outputs {
            match self.channels.iter().find(|c| !c.input && c.channel == output) {
                Some(channel) => period.write(output, self.half(channel, half).map(|from| unsafe { *from })),
                None => period.write(output, std::iter::repeat_n(0.0, self.size)),
            }
        }
    }
    fn tell(&self, what: i32) {
        let ask = self.callbacks.message;
        unsafe {
            if ask(message::SELECTOR_SUPPORTED, what, std::ptr::null_mut(), std::ptr::null_mut()) == 1 {
                ask(what, 0, std::ptr::null_mut(), std::ptr::null_mut());
            }
        }
    }
}

struct Run {
    period: Period,
    buffers: std::sync::Arc<Buffers>,
    /// The half that the program fills now
    filling: Option<usize>,
}

impl Run {
    fn finish(&mut self) {
        if let Some(half) = self.filling.take() {
            self.buffers.play(half, &self.period);
            self.period.finish();
        }
    }
}

/// What the callback's thread shares with the program's.
#[derive(Default)]
pub struct Live {
    /// Never held while the program is called
    run: Mutex<Option<Run>>,
    /// The program says when its outputs are ready
    pub tells: AtomicBool,
    /// It was started without saying that, so it has a period more
    pub spare: AtomicBool,
    pub position: AtomicU64,
    pub time: AtomicU64,
}

impl Live {
    fn lock(&self) -> MutexGuard<'_, Option<Run>> {
        self.run.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn begin(&self, period: Period, buffers: std::sync::Arc<Buffers>) {
        self.position.store(0, Relaxed);
        self.time.store(now(), Relaxed);
        *self.lock() = Some(Run { period, buffers, filling: None });
    }
    pub fn outputs_are_ready(&self) {
        self.tells.store(true, Relaxed);
        if let Some(run) = &mut *self.lock() {
            run.finish();
        }
    }
    /// Lets the program work on a half.
    fn switch(&self, buffers: &Buffers, half: usize, position: &mut u64) {
        let time = now();
        self.position.store(*position, Relaxed);
        self.time.store(time, Relaxed);
        if buffers.with_time {
            let mut info = Time::default();
            info.info.system_time = time.into();
            info.info.position = (*position).into();
            info.info.rate = buffers.rate;
            info.info.flags = TIME_VALID;
            let call = buffers.callbacks.switch_with_time;
            unsafe { call(&mut info, half as i32, 1) };
        } else {
            let call = buffers.callbacks.switch;
            unsafe { call(half as i32, 1) };
        }
        *position += buffers.size as u64;
    }
}

pub fn run(client: &Client, buffers: &Buffers, live: &Live, stop: &AtomicBool, news: bool) {
    let mut task = 0;
    let _ = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) };
    let length = Duration::from_secs_f64(buffers.size as f64 / buffers.rate);
    let (mut half, mut position) = (0, 0);
    let mut last = (client.clock(), Instant::now());
    // while the mixer is gone, or has other channels now, the program goes on with silence: when it's next
    let mut alone: Option<Instant> = None;
    let mut outdated = false;
    if news {
        buffers.tell(message::LATENCIES_CHANGED);
    }
    let mut delay = live.lock().as_ref().map_or(0, |r| r.period.delay());
    while !stop.load(Acquire) {
        if !outdated && client.is_outdated() {
            outdated = true;
            alone = alone.or(Some(Instant::now()));
            buffers.tell(message::RESET_REQUEST);
        }
        let clock = client.clock();
        if clock != last.0 {
            last = (clock, Instant::now());
            if !outdated
                && alone.take().is_some()
                && let Some(run) = &mut *live.lock()
            {
                run.filling = None;
                run.period.resume();
            }
        } else if alone.is_none() && last.1.elapsed() > GONE {
            alone = Some(Instant::now());
            if let Some(run) = &mut *live.lock() {
                run.filling = None;
                run.period.pause();
            }
        }
        if let Some(next) = &mut alone {
            let now = Instant::now();
            if now < *next {
                client.wait((*next - now).max(Duration::from_millis(1)));
                continue;
            }
            *next = if now - *next > GONE { now } else { *next + length };
            buffers.record(half, None);
            live.switch(buffers, half, &mut position);
            half ^= 1;
            continue;
        }
        loop {
            {
                let mut run = live.lock();
                let Some(run) = &mut *run else { return };
                if run.filling.is_some() {
                    // It didn't say that it's done, so it has until the next switch.
                    if run.period.ahead() < 2 * buffers.size as u64 {
                        break;
                    }
                    run.finish();
                }
                if !run.period.is_due() {
                    break;
                }
                buffers.record(half, Some(&run.period));
                run.filling = Some(half);
            }
            live.switch(buffers, half, &mut position);
            half ^= 1;
            if stop.load(Acquire) {
                break;
            }
        }
        let now = live.lock().as_ref().map_or(0, |r| r.period.delay());
        if std::mem::replace(&mut delay, now) != now {
            buffers.tell(message::LATENCIES_CHANGED);
        }
        client.wait(Duration::from_millis(20));
    }
    // the program's sound ends here
    *live.lock() = None;
}

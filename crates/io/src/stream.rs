//! What every kind of audio stream has in common.

use busmix_engine::{DEVICE_PAIRS, Frame, MAX_BLOCK};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// How a stream's blocks look.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shape {
    pub rate: u32,
    /// Those of the device, at most [`Shape::MOST`]
    pub channels: usize,
}

impl Shape {
    pub const MOST: usize = 2 * DEVICE_PAIRS;

    pub fn new(rate: u32, channels: usize) -> Self {
        Self { rate, channels: channels.clamp(1, Self::MOST) }
    }
    /// How many follow one another in a block for each frame. With an odd number of channels, the last has an empty
    /// place beside it.
    pub fn pairs(self) -> usize {
        self.channels.div_ceil(2)
    }
}

/// Gets each block recorded, on an audio thread, with the time in nanoseconds ([`busmix_engine::now_ns`]).
pub type InputFn = Box<dyn FnMut(&[Frame], u64) + Send>;
/// Fills each block to play, on an audio thread.
pub type OutputFn = Box<dyn FnMut(&mut [Frame], u64) + Send>;

/// Without a block for this long, a stream counts as failed.
const STALLED: Duration = Duration::from_secs(2);

/// What an audio thread reports.
#[derive(Default)]
pub struct Activity {
    pub frames: AtomicU64,
    /// Something other than digital silence came in
    pub heard: AtomicBool,
    /// Times the system said that audio was lost
    pub lost: AtomicU64,
    /// How long after its callback an output is heard, in nanoseconds
    ahead: AtomicU64,
}

impl Activity {
    /// With so many pairs for each frame
    pub(crate) fn input(&self, frames: &[Frame], pairs: usize) {
        self.frames.fetch_add((frames.len() / pairs) as u64, Relaxed);
        if !self.heard.load(Relaxed) && frames.iter().any(|f| *f != [0.0; 2]) {
            self.heard.store(true, Relaxed);
        }
    }
    pub(crate) fn output(&self, frames: usize) {
        self.frames.fetch_add(frames as u64, Relaxed);
    }
    /// For an output: this callback's first frame is heard so many nanoseconds after it began.
    pub(crate) fn heard_in(&self, ns: f64) {
        let last = self.ahead();
        // callbacks don't come exactly when they should
        let far = (ns - last).abs() > 5e6;
        self.ahead.store((if far { ns } else { last + (ns - last) / 64.0 }).max(0.0).to_bits(), Relaxed);
    }
    /// The same on the whole, as far as the device says. 0 if it doesn't.
    pub(crate) fn ahead(&self) -> f64 {
        f64::from_bits(self.ahead.load(Relaxed))
    }
}

/// The system's side of a stream. Dropping it stops the stream; no callback runs after that.
pub(crate) trait Backend: Send {
    /// Why the stream has ended or has to be reopened.
    fn failure(&mut self) -> Option<String>;
    /// It still runs, but should be opened again to have everything.
    fn is_old(&mut self) -> bool {
        false
    }
}

/// A running stream.
pub struct Stream {
    pub shape: Shape,
    /// Frames in each block, and the fewest and most the device can have. 0 if that isn't the device's to say.
    pub block: u32,
    pub blocks: [u32; 2],
    pub activity: Arc<Activity>,
    backend: Box<dyn Backend>,
    last: (u64, Instant),
    may_idle: bool,
}

impl Stream {
    pub(crate) fn new(shape: Shape, activity: Arc<Activity>, backend: Box<dyn Backend>) -> Self {
        Self { shape, block: 0, blocks: [0; 2], activity, backend, last: (0, Instant::now()), may_idle: false }
    }
    pub(crate) fn blocks(mut self, block: u32, least: u32, most: u32) -> Self {
        (self.block, self.blocks) = (block, [least, most]);
        self
    }
    /// For a stream that gets no blocks while nobody uses the other side.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn may_idle(mut self) -> Self {
        self.may_idle = true;
        self
    }
    pub fn failure(&mut self) -> Option<String> {
        let frames = self.activity.frames.load(Relaxed);
        if frames != self.last.0 {
            self.last = (frames, Instant::now());
        } else if !self.may_idle && self.last.1.elapsed() > STALLED {
            return Some("the device stopped responding".into());
        }
        self.backend.failure()
    }
    pub(crate) fn is_old(&mut self) -> bool {
        self.backend.is_old()
    }
}

/// Room for the largest block
pub(crate) fn scratch(pairs: usize) -> Box<[Frame]> {
    vec![[0.0; 2]; MAX_BLOCK * pairs].into()
}

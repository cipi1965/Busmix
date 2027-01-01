//! Carries audio from one device's clock to another's.
//!
//! The sender timestamps every block, so the receiver knows how far the sender has got at any moment, not just
//! after each block. It keeps that distance constant by resampling very slightly faster or slower.

use crate::resample::{Quality, Resampler};
use crate::{DEVICE_PAIRS, Frame};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*, fence};

/// How long the correction takes to settle. Slow enough that pitch never audibly wavers.
const SETTLE_SECONDS: f64 = 5.0;
/// Real clocks are within 0.02 % of each other. More than this means something else is wrong.
const MAX_CORRECTION: f64 = 0.005;
/// With this much too little, a link could run dry soon: it fills up at a rate that nobody hears yet.
const SHORT_SECONDS: f64 = 0.001;
const FILLING: f64 = 0.003;
/// How far apart the two sides may be for the correction to learn from it at full speed.
const CLOCK_SECONDS: f64 = 0.0005;
/// Room for callbacks that come late, to begin with and at most.
const MARGIN_SECONDS: f64 = 0.002;
const MAX_MARGIN_SECONDS: f64 = 0.1;
/// Without blocks for this long, the sender has stopped, rather than being late.
const STOPPED_NS: u64 = 250_000_000;
const FADE_SECONDS: f64 = 0.005;

struct Shared {
    /// The pairs that anything is sent in, a bit each
    used: AtomicU32,
    /// Odd while `written` and `at_ns` are being changed
    version: AtomicU32,
    written: AtomicU64,
    at_ns: AtomicU64,
    largest_block: AtomicU32,
    dropped: AtomicU64,
    underruns: AtomicU64,
    resyncs: AtomicU64,
    correction: AtomicU64,
    delay: AtomicU64,
    target: AtomicU64,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            used: AtomicU32::new(u32::MAX),
            version: Default::default(),
            written: Default::default(),
            at_ns: Default::default(),
            largest_block: Default::default(),
            dropped: Default::default(),
            underruns: Default::default(),
            resyncs: Default::default(),
            correction: Default::default(),
            delay: Default::default(),
            target: Default::default(),
        }
    }
}

/// How a link is doing. Can be read from any thread.
#[derive(Clone)]
pub struct LinkStats(Arc<Shared>);

impl LinkStats {
    /// Times the receiver ran out of audio while the sender was still running.
    pub fn underruns(&self) -> u64 {
        self.0.underruns.load(Relaxed)
    }
    /// Times the two sides were too far apart to correct smoothly.
    pub fn resyncs(&self) -> u64 {
        self.0.resyncs.load(Relaxed)
    }
    /// Frames that didn't fit because the receiver had stopped.
    pub fn dropped(&self) -> u64 {
        self.0.dropped.load(Relaxed)
    }
    /// The difference between the clocks, in parts per million.
    pub fn drift_ppm(&self) -> f64 {
        f64::from_bits(self.0.correction.load(Relaxed)) * 1e6
    }
    /// Frames (of the sender's) between a sample being sent and received.
    pub fn delay(&self) -> f64 {
        f64::from_bits(self.0.delay.load(Relaxed))
    }
    /// What that is on the whole. Unlike the delay itself, it doesn't change with when blocks happen to come. 0 before
    /// there is any to receive.
    pub fn target(&self) -> f64 {
        f64::from_bits(self.0.target.load(Relaxed))
    }
}

pub struct Sender {
    ring: rtrb::Producer<Frame>,
    shared: Arc<Shared>,
    pairs: usize,
    written: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Waiting for enough audio to start
    Filling,
    Running,
}

pub struct Receiver {
    ring: rtrb::Consumer<Frame>,
    shared: Arc<Shared>,
    pairs: usize,
    /// The pairs that are wanted, a bit each
    pub(crate) used: u32,
    /// Both sides run in the same callback, so there's nothing to wait for
    direct: bool,
    resampler: Resampler,
    state: State,
    in_rate: f64,
    /// Input frames per output frame, if both clocks were exact
    step: f64,
    /// Frames taken from the ring, and the fraction of the next one already passed
    read: u64,
    fraction: f64,
    seen: (u64, u64),
    /// Dropped frames already dealt with
    dropped: u64,
    largest_pull: usize,
    margin: f64,
    smoothed: f64,
    integral: f64,
    fade: f32,
    fade_step: f32,
    last: Box<[Frame]>,
}

/// Joins a sender running at `in_rate` to a receiver running at `out_rate` (in Hz).
pub fn link(in_rate: u32, out_rate: u32) -> (Sender, Receiver) {
    link_with(in_rate, out_rate, Quality::HIGH)
}

pub fn link_with(in_rate: u32, out_rate: u32, quality: Quality) -> (Sender, Receiver) {
    new(in_rate, out_rate, quality, 1, false)
}
/// One for several pairs of channels, which stay together exactly.
pub fn link_wide(in_rate: u32, out_rate: u32, pairs: usize) -> (Sender, Receiver) {
    new(in_rate, out_rate, Quality::HIGH, pairs, false)
}
/// Joins two sides that run one after the other in the same callback. Nothing is delayed or resampled.
pub fn direct(rate: u32, pairs: usize) -> (Sender, Receiver) {
    new(rate, rate, Quality::DRAFT, pairs, true)
}

fn new(in_rate: u32, out_rate: u32, quality: Quality, pairs: usize, direct: bool) -> (Sender, Receiver) {
    assert!(in_rate >= 8000 && out_rate >= 8000, "sample rates from 8 kHz");
    assert!((1..=DEVICE_PAIRS).contains(&pairs), "up to {DEVICE_PAIRS} pairs of channels");
    // half a second
    let (producer, ring) = rtrb::RingBuffer::new(in_rate as usize / 2 * pairs);
    let shared = Arc::new(Shared::default());
    let step = in_rate as f64 / out_rate as f64;
    let receiver = Receiver {
        ring,
        shared: shared.clone(),
        pairs,
        used: u32::MAX,
        direct,
        resampler: Resampler::new(quality, step, pairs),
        state: State::Filling,
        in_rate: in_rate as f64,
        step,
        read: 0,
        fraction: 0.0,
        seen: (0, 0),
        dropped: 0,
        largest_pull: 0,
        margin: MARGIN_SECONDS * in_rate as f64,
        smoothed: 0.0,
        integral: 0.0,
        fade: 0.0,
        fade_step: (1.0 / (FADE_SECONDS * out_rate as f64)) as f32,
        last: vec![[0.0; 2]; pairs].into(),
    };
    (Sender { ring: producer, shared, pairs, written: 0 }, receiver)
}

impl Sender {
    pub fn pairs(&self) -> usize {
        self.pairs
    }
    /// Says in which pairs anything is sent, a bit each: the others needn't be resampled.
    pub(crate) fn set_used(&self, pairs: u32) {
        self.shared.used.store(pairs, Relaxed);
    }
    /// The blocks will be at least this large.
    pub(crate) fn make_room(&self, frames: u32) {
        self.shared.largest_block.fetch_max(frames, Relaxed);
    }
    /// The next blocks say how large they are.
    pub(crate) fn forget_blocks(&self, now: u32) {
        let before = self.shared.largest_block.load(Relaxed);
        self.shared.largest_block.store(now.max(before / 4), Relaxed);
    }
    /// Sends a block that was complete at `now_ns`. With several pairs, those of each frame come one after the other.
    pub fn push(&mut self, frames: impl ExactSizeIterator<Item = Frame>, now_ns: u64) {
        let count = frames.len() / self.pairs;
        let fits = count.min(self.ring.slots() / self.pairs);
        if fits < count {
            self.shared.dropped.fetch_add((count - fits) as u64, Relaxed);
        }
        if let Ok(chunk) = self.ring.write_chunk_uninit(fits * self.pairs) {
            self.written += (chunk.fill_from_iter(frames.take(fits * self.pairs)) / self.pairs) as u64;
        }
        self.shared.largest_block.fetch_max(count as u32, Relaxed);
        let version = self.shared.version.load(Relaxed);
        self.shared.version.store(version.wrapping_add(1), Relaxed);
        fence(Release);
        self.shared.written.store(self.written, Relaxed);
        self.shared.at_ns.store(now_ns, Relaxed);
        self.shared.version.store(version.wrapping_add(2), Release);
    }
    pub fn stats(&self) -> LinkStats {
        LinkStats(self.shared.clone())
    }
}

impl Receiver {
    pub fn stats(&self) -> LinkStats {
        LinkStats(self.shared.clone())
    }
    pub fn state(&self) -> State {
        self.state
    }
    pub fn pairs(&self) -> usize {
        self.pairs
    }

    /// It will be asked for at least this many frames at once.
    pub(crate) fn make_room(&mut self, frames: u32) {
        self.largest_pull = self.largest_pull.max(frames as usize);
    }
    pub(crate) fn forget_blocks(&mut self, now: u32) {
        self.largest_pull = (now as usize).max(self.largest_pull / 4);
    }

    /// The sender's last block: frames sent until then, and when.
    fn sent(&mut self) -> (u64, u64) {
        for _ in 0..4 {
            let before = self.shared.version.load(Acquire);
            let value = (self.shared.written.load(Relaxed), self.shared.at_ns.load(Relaxed));
            fence(Acquire);
            if before.is_multiple_of(2) && self.shared.version.load(Relaxed) == before {
                self.seen = value;
                break;
            }
        }
        self.seen
    }

    /// Fills `out` with the next frames, needed at `now_ns`. Silence if there's nothing to play. With several pairs, those
    /// of each frame come one after the other.
    pub fn pull(&mut self, out: &mut [Frame], now_ns: u64) {
        let pairs = self.pairs;
        self.run(out.len() / pairs, now_ns, |i, pair, frame| out[i * pairs + pair] = frame);
    }

    /// Gives the next frames of each pair to `out`, with their place in the block and the pair. Those that aren't used
    /// are silent.
    #[inline]
    pub(crate) fn run(&mut self, frames: usize, now_ns: u64, mut out: impl FnMut(usize, usize, Frame)) {
        if self.direct {
            // what's left from before would only add delay
            let old = (self.ring.slots() / self.pairs).saturating_sub(frames);
            self.discard(old);
            for i in 0..frames {
                (0..self.pairs).for_each(|p| out(i, p, self.ring.pop().unwrap_or_default()));
            }
            return;
        }
        let used = self.used & self.shared.used.load(Relaxed);
        let dropped = self.shared.dropped.load(Relaxed);
        if dropped != self.dropped {
            // We paused for so long that the ring filled up: what's in it is old
            self.dropped = dropped;
            self.discard(self.ring.slots() / self.pairs);
            self.refill();
        }
        let (written, at_ns) = self.sent();
        let since = now_ns.saturating_sub(at_ns);
        let block = self.shared.largest_block.load(Relaxed) as f64;
        let stopped = written == 0 || since > STOPPED_NS;
        // where the sender is now, between its blocks
        let sender = written as f64 + (since as f64 * self.in_rate / 1e9).min(block);
        let delay = sender - self.read as f64 - self.fraction;
        self.largest_pull = self.largest_pull.max(frames);
        let target = block + self.largest_pull as f64 * self.step + self.margin;
        if written > 0 {
            self.shared.target.store((target + self.resampler.delay() as f64).to_bits(), Relaxed);
        }

        if self.state == State::Running && delay > target * 3.0 + self.in_rate * 0.05 {
            self.shared.resyncs.fetch_add(1, Relaxed);
            self.refill();
        }
        if self.state == State::Filling {
            // Start only with everything this block and the wait for the next one need
            if stopped || delay < target {
                self.fade_out(0..frames, out);
                return;
            }
            self.discard(((delay - target) as usize).min(self.ring.slots() / self.pairs));
            self.state = State::Running;
            self.smoothed = 0.0;
        } else {
            let seconds = frames as f64 * self.step / self.in_rate;
            let error = delay - target;
            self.smoothed += (error - self.smoothed) * (seconds / 0.2).min(1.0);
            let gain = 1.0 / (SETTLE_SECONDS * self.in_rate);
            // Clocks differ so little that this is all they cause. More comes from a side that stood still for a moment:
            // taking that for a difference would go too far when catching up, and run dry.
            let most = CLOCK_SECONDS * self.in_rate;
            let learned = self.smoothed.clamp(-most, most);
            self.integral += learned * gain * seconds / (4.0 * SETTLE_SECONDS);
            self.integral = self.integral.clamp(-MAX_CORRECTION, MAX_CORRECTION);
        }
        let gain = 1.0 / (SETTLE_SECONDS * self.in_rate);
        let correction = (self.smoothed * gain + self.integral).clamp(-MAX_CORRECTION, MAX_CORRECTION);
        let short = self.smoothed < -SHORT_SECONDS * self.in_rate;
        let correction = if short { correction.min(-FILLING) } else { correction };
        self.shared.correction.store(self.integral.to_bits(), Relaxed);
        self.shared.delay.store((delay + self.resampler.delay() as f64).to_bits(), Relaxed);

        let step = self.step * (1.0 + correction);
        for i in 0..frames {
            self.fraction += step;
            while self.fraction >= 1.0 {
                let Ok(first) = self.ring.pop() else {
                    if !stopped {
                        self.shared.underruns.fetch_add(1, Relaxed);
                        self.margin = (self.margin * 1.5).min(MAX_MARGIN_SECONDS * self.in_rate);
                    }
                    self.refill();
                    self.fade_out(i..frames, out);
                    return;
                };
                let ring = &mut self.ring;
                self.resampler.push(|pair| if pair == 0 { first } else { ring.pop().unwrap_or_default() });
                self.read += 1;
                self.fraction -= 1.0;
            }
            self.fade = (self.fade + self.fade_step).min(1.0);
            for (pair, last) in self.last.iter_mut().enumerate() {
                *last = if used & 1 << pair != 0 {
                    self.resampler.sample(pair, self.fraction).map(|s| s * self.fade)
                } else {
                    [0.0; 2]
                };
                out(i, pair, *last);
            }
        }
    }

    fn discard(&mut self, frames: usize) {
        if let Ok(chunk) = self.ring.read_chunk(frames * self.pairs) {
            chunk.commit_all();
            self.read += frames as u64;
        }
    }

    fn refill(&mut self) {
        self.state = State::Filling;
        self.fraction = 0.0;
        self.fade = 0.0;
        self.resampler.clear();
    }

    /// Lets the last sample die away instead of stopping dead, which would click.
    fn fade_out(&mut self, frames: std::ops::Range<usize>, mut out: impl FnMut(usize, usize, Frame)) {
        for i in frames {
            for (pair, last) in self.last.iter_mut().enumerate() {
                *last = last.map(|s| if s.abs() < 1e-6 { 0.0 } else { s * 0.98 });
                out(i, pair, *last);
            }
        }
    }
}

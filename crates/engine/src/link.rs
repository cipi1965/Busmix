//! Carries audio from one device's clock to another's.
//!
//! The sender timestamps every block, so the receiver knows how far the sender has got at any moment, not just
//! after each block. It keeps that distance constant by resampling very slightly faster or slower.

use crate::Frame;
use crate::resample::{Quality, Resampler};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*, fence};

/// How long the correction takes to settle. Slow enough that pitch never audibly wavers.
const SETTLE_SECONDS: f64 = 5.0;
/// Real clocks are within 0.02 % of each other. More than this means something else is wrong.
const MAX_CORRECTION: f64 = 0.005;
/// How far apart the two sides may be for the correction to learn from it at full speed.
const CLOCK_SECONDS: f64 = 0.0005;
/// Room for callbacks that come late, to begin with and at most.
const MARGIN_SECONDS: f64 = 0.002;
const MAX_MARGIN_SECONDS: f64 = 0.1;
/// Without blocks for this long, the sender has stopped, rather than being late.
const STOPPED_NS: u64 = 250_000_000;
const FADE_SECONDS: f64 = 0.005;

#[derive(Default)]
struct Shared {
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
}

pub struct Sender {
    ring: rtrb::Producer<Frame>,
    shared: Arc<Shared>,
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
    last: Frame,
}

/// Joins a sender running at `in_rate` to a receiver running at `out_rate` (in Hz).
pub fn link(in_rate: u32, out_rate: u32) -> (Sender, Receiver) {
    link_with(in_rate, out_rate, Quality::HIGH)
}

pub fn link_with(in_rate: u32, out_rate: u32, quality: Quality) -> (Sender, Receiver) {
    assert!(in_rate >= 8000 && out_rate >= 8000, "sample rates from 8 kHz");
    // half a second
    let (producer, ring) = rtrb::RingBuffer::new(in_rate as usize / 2);
    let shared = Arc::new(Shared::default());
    let step = in_rate as f64 / out_rate as f64;
    let receiver = Receiver {
        ring,
        shared: shared.clone(),
        resampler: Resampler::new(quality, step),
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
        last: [0.0; 2],
    };
    (Sender { ring: producer, shared, written: 0 }, receiver)
}

impl Sender {
    /// Sends a block that was complete at `now_ns`.
    pub fn push(&mut self, frames: impl ExactSizeIterator<Item = Frame>, now_ns: u64) {
        let count = frames.len();
        let fits = count.min(self.ring.slots());
        if fits < count {
            self.shared.dropped.fetch_add((count - fits) as u64, Relaxed);
        }
        if let Ok(chunk) = self.ring.write_chunk_uninit(fits) {
            self.written += chunk.fill_from_iter(frames.take(fits)) as u64;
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

    /// Fills `out` with the next frames, needed at `now_ns`. Silence if there's nothing to play.
    pub fn pull(&mut self, out: &mut [Frame], now_ns: u64) {
        let dropped = self.shared.dropped.load(Relaxed);
        if dropped != self.dropped {
            // We paused for so long that the ring filled up: what's in it is old
            self.dropped = dropped;
            self.discard(self.ring.slots());
            self.refill();
        }
        let (written, at_ns) = self.sent();
        let since = now_ns.saturating_sub(at_ns);
        let block = self.shared.largest_block.load(Relaxed) as f64;
        let stopped = written == 0 || since > STOPPED_NS;
        // where the sender is now, between its blocks
        let sender = written as f64 + (since as f64 * self.in_rate / 1e9).min(block);
        let delay = sender - self.read as f64 - self.fraction;
        self.largest_pull = self.largest_pull.max(out.len());
        let target = block + self.largest_pull as f64 * self.step + self.margin;

        if self.state == State::Running && delay > target * 3.0 + self.in_rate * 0.05 {
            self.shared.resyncs.fetch_add(1, Relaxed);
            self.refill();
        }
        if self.state == State::Filling {
            // Start only with everything this block and the wait for the next one need
            if stopped || delay < target {
                self.fade_out(out);
                return;
            }
            self.discard(((delay - target) as usize).min(self.ring.slots()));
            self.state = State::Running;
            self.smoothed = 0.0;
        } else {
            let seconds = out.len() as f64 * self.step / self.in_rate;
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
        self.shared.correction.store(self.integral.to_bits(), Relaxed);
        self.shared.delay.store((delay + self.resampler.delay() as f64).to_bits(), Relaxed);

        let step = self.step * (1.0 + correction);
        for i in 0..out.len() {
            self.fraction += step;
            while self.fraction >= 1.0 {
                let Ok(frame) = self.ring.pop() else {
                    if !stopped {
                        self.shared.underruns.fetch_add(1, Relaxed);
                        self.margin = (self.margin * 1.5).min(MAX_MARGIN_SECONDS * self.in_rate);
                    }
                    self.refill();
                    self.fade_out(&mut out[i..]);
                    return;
                };
                self.resampler.push(frame);
                self.read += 1;
                self.fraction -= 1.0;
            }
            let [l, r] = self.resampler.sample(self.fraction);
            self.fade = (self.fade + self.fade_step).min(1.0);
            self.last = [l * self.fade, r * self.fade];
            out[i] = self.last;
        }
    }

    fn discard(&mut self, frames: usize) {
        if let Ok(chunk) = self.ring.read_chunk(frames) {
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
    fn fade_out(&mut self, out: &mut [Frame]) {
        for frame in out {
            self.last = self.last.map(|s| if s.abs() < 1e-6 { 0.0 } else { s * 0.98 });
            *frame = self.last;
        }
    }
}

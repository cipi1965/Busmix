use crate::memory::{Memory, RING, Signal};
use busmix_engine::{Frame, Insert, MAX_BLOCK};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

/// A smaller block than before shortens the delay only after this long.
const SETTLE_SECONDS: u64 = 2;

#[derive(Default)]
pub struct LaneStats {
    /// How much later the sound comes, in frames
    pub delay: AtomicU32,
    /// Times the plugins weren't ready in time, so that the sound went on without them
    pub late: AtomicU64,
}

/// The mixer's end of a lane. Positions count the frames it was given.
pub struct Lane {
    memory: Arc<Memory>,
    index: usize,
    signal: Arc<Signal>,
    stats: Arc<LaneStats>,
    rate: u32,
    position: u64,
    /// Added to the lane's count, it's the position
    base: u64,
    /// From where on the other side has heard everything
    heard_from: u64,
    /// Everything before is silence
    silent_until: u64,
    delay: u64,
    /// The largest block lately, and since when
    largest: (u64, u64),
    /// The other side is far behind: nothing more is sent until it has caught up
    stalled: bool,
    /// The last block came from the plugins
    wet: bool,
    /// The sound as it came
    dry: Box<[Frame]>,
}

impl Lane {
    /// `signal` wakes the other side. Only one of these may run for each lane of a memory, and the next
    /// goes on where it stopped.
    pub fn new(memory: Arc<Memory>, index: usize, signal: Arc<Signal>, rate: u32) -> Self {
        // a full ring before the start, so that there's always something earlier
        let position = RING as u64;
        Self {
            memory,
            index,
            signal,
            stats: Arc::default(),
            rate,
            position,
            base: position,
            heard_from: position,
            silent_until: position,
            delay: 0,
            largest: (0, position),
            // it finds out where the other side is
            stalled: true,
            wet: false,
            dry: vec![[0.0; 2]; RING].into(),
        }
    }
    pub fn stats(&self) -> Arc<LaneStats> {
        self.stats.clone()
    }

    /// One block is the least that gives the other side time to work. Returns whether the delay changed.
    fn set_delay(&mut self, block: u64) -> bool {
        self.largest.0 = self.largest.0.max(block);
        let mut wanted = self.delay.max(block);
        if self.position - self.largest.1 > SETTLE_SECONDS * self.rate as u64 {
            wanted = self.largest.0;
            self.largest = (block, self.position);
        }
        self.stats.delay.store(wanted as u32, Relaxed);
        std::mem::replace(&mut self.delay, wanted) != wanted
    }
}

impl Insert for Lane {
    fn run(&mut self, audio: &mut [Frame]) -> bool {
        let block = audio.len() as u64;
        let moved = self.set_delay(block);
        let start = self.position;
        self.position += block;
        for (i, frame) in audio.iter().enumerate() {
            self.dry[(start as usize + i) % RING] = *frame;
        }

        let ring = &self.memory.shared().lanes[self.index];
        let (sent, done) = (ring.sent.0.load(Relaxed), ring.done.0.load(Acquire));
        if self.stalled && sent == done {
            self.stalled = false;
            self.base = start - sent;
            self.heard_from = start;
        }
        self.stalled |= sent.wrapping_sub(done) + block > RING as u64;
        if !self.stalled {
            // the other side has finished with these
            unsafe { ring.input.write(sent, audio) };
            ring.sent.0.store(sent + block, Release);
            self.signal.raise();
        }

        let from = start - self.delay;
        let wet = !self.stalled && from >= self.heard_from && done >= from + block - self.base;
        if wet {
            // finished, and not written again before a full ring later
            unsafe { ring.output.read(from - self.base, audio) };
        } else {
            for (i, frame) in audio.iter_mut().enumerate() {
                let at = from + i as u64;
                *frame = if at < self.silent_until { [0.0; 2] } else { self.dry[at as usize % RING] };
            }
        }
        let was_wet = std::mem::replace(&mut self.wet, wet);
        if was_wet && !wet && !moved {
            self.stats.late.fetch_add(1, Relaxed);
        }
        moved || was_wet != wet
    }

    fn reset(&mut self) {
        self.silent_until = self.position;
        self.heard_from = self.position;
        self.wet = false;
    }
}

/// What the other side does with the sound.
pub trait Work {
    /// Replaces the audio. `current` takes the key of the plugin that's at it.
    fn run(&mut self, audio: &mut [Frame], current: &AtomicU64);
}

/// The other end of a lane. Runs on a thread of its own.
pub struct Worker {
    memory: Arc<Memory>,
    index: usize,
    signal: Arc<Signal>,
    block: Box<[Frame]>,
}

impl Worker {
    pub fn new(memory: Arc<Memory>, index: usize, signal: Arc<Signal>) -> Self {
        Self { memory, index, signal, block: vec![[0.0; 2]; MAX_BLOCK].into() }
    }
    /// Waits for sound and works on what there is.
    pub fn step(&mut self, work: &mut impl Work) {
        let Self { memory, index, signal, block } = self;
        let ring = &memory.shared().lanes[*index];
        signal.wait();
        loop {
            let (sent, done) = (ring.sent.0.load(Acquire), ring.done.0.load(Relaxed));
            let frames = sent.wrapping_sub(done).min(MAX_BLOCK as u64);
            if frames == 0 {
                return;
            }
            let block = &mut block[..frames as usize];
            // the mixer doesn't touch these until they're done
            unsafe { ring.input.read(done, block) };
            work.run(block, &ring.current.0);
            unsafe { ring.output.write(done, block) };
            ring.done.0.store(done + frames, Release);
        }
    }
}

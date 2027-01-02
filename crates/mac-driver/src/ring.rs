//! The audio in a cable, addressed by sample time. One thread writes; any number read. Should two write for a moment,
//! when a cable has just taken the place of another, the audio may be wrong but nothing worse happens.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::*};

pub const FRAMES: i64 = 16_384;
/// The most pairs of channels
pub const PAIRS: usize = 4;

pub struct Ring {
    /// The pairs of each frame, one after the other. Both floats are in one word, so that a pair is never half old. Only
    /// as much of it is touched as there are pairs.
    frames: [AtomicU64; FRAMES as usize * PAIRS],
    /// Sample times from `start` to `end` have been written
    start: AtomicI64,
    end: AtomicI64,
}

impl Ring {
    pub const fn new() -> Self {
        Self {
            frames: [const { AtomicU64::new(0) }; FRAMES as usize * PAIRS],
            start: AtomicI64::new(0),
            end: AtomicI64::new(0),
        }
    }
    fn frame(&self, time: i64, pairs: usize) -> &[AtomicU64] {
        &self.frames[time.rem_euclid(FRAMES) as usize * pairs..][..pairs]
    }

    /// Forgets everything, for another cable.
    pub fn clear(&self) {
        self.end.store(i64::MIN, SeqCst);
        self.start.store(i64::MIN, SeqCst);
    }

    /// The pairs of each frame are one after the other, 1 to [`PAIRS`] and always as many until it's cleared.
    pub fn write(&self, time: i64, pairs: usize, input: &[[f32; 2]]) {
        let end = self.end.load(Relaxed);
        // `end` may be the lowest number there is, so nothing here may overflow
        let ahead = time.saturating_sub(end);
        if (1..FRAMES / 2).contains(&ahead) {
            // the host skipped a little
            (end..time).flat_map(|t| self.frame(t, pairs)).for_each(|f| f.store(0, Relaxed));
        } else if !(-FRAMES / 2..=0).contains(&ahead) {
            // a new beginning: nothing from before may be heard again
            self.end.store(i64::MIN, SeqCst);
            self.start.store(time, SeqCst);
        }
        for (i, input) in input.chunks_exact(pairs).enumerate() {
            for (to, f) in self.frame(time + i as i64, pairs).iter().zip(input) {
                to.store((f[0].to_bits() as u64) << 32 | f[1].to_bits() as u64, Relaxed);
            }
        }
        let written = time + (input.len() / pairs) as i64;
        if written > self.end.load(Relaxed) {
            self.end.store(written, Release);
        }
    }

    /// What was written for these sample times; silence where nothing was.
    pub fn read(&self, time: i64, pairs: usize, output: &mut [[f32; 2]]) {
        self.read_some(time, pairs, pairs, output);
    }
    /// Only the first pair of each frame
    pub fn read_first(&self, time: i64, pairs: usize, output: &mut [[f32; 2]]) {
        self.read_some(time, pairs, 1, output);
    }
    fn read_some(&self, time: i64, pairs: usize, wanted: usize, output: &mut [[f32; 2]]) {
        let end = self.end.load(Acquire);
        let start = self.start.load(Acquire).max(end.saturating_sub(FRAMES));
        for (i, output) in output.chunks_exact_mut(wanted).enumerate() {
            let t = time + i as i64;
            let there = (start..end).contains(&t);
            for (f, from) in output.iter_mut().zip(self.frame(t, pairs)) {
                let word = if there { from.load(Relaxed) } else { 0 };
                *f = [f32::from_bits((word >> 32) as u32), f32::from_bits(word as u32)];
            }
        }
    }
}

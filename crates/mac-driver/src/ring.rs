//! The audio in a cable, addressed by sample time. One thread writes; any number read. Should two write for a moment,
//! when a cable has just taken the place of another, the audio may be wrong but nothing worse happens.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::*};

pub const FRAMES: i64 = 16_384;

pub struct Ring {
    /// Stereo frames, both floats in one word so that a frame is never half old
    frames: [AtomicU64; FRAMES as usize],
    /// Sample times from `start` to `end` have been written
    start: AtomicI64,
    end: AtomicI64,
}

impl Ring {
    pub const fn new() -> Self {
        Self {
            frames: [const { AtomicU64::new(0) }; FRAMES as usize],
            start: AtomicI64::new(0),
            end: AtomicI64::new(0),
        }
    }
    fn frame(&self, time: i64) -> &AtomicU64 {
        &self.frames[time.rem_euclid(FRAMES) as usize]
    }

    /// Forgets everything, for another cable.
    pub fn clear(&self) {
        self.end.store(i64::MIN, SeqCst);
        self.start.store(i64::MIN, SeqCst);
    }

    pub fn write(&self, time: i64, input: &[[f32; 2]]) {
        let end = self.end.load(Relaxed);
        // `end` may be the lowest number there is, so nothing here may overflow
        let ahead = time.saturating_sub(end);
        if (1..FRAMES / 2).contains(&ahead) {
            // the host skipped a little
            (end..time).for_each(|t| self.frame(t).store(0, Relaxed));
        } else if !(-FRAMES / 2..=0).contains(&ahead) {
            // a new beginning: nothing from before may be heard again
            self.end.store(i64::MIN, SeqCst);
            self.start.store(time, SeqCst);
        }
        for (i, f) in input.iter().enumerate() {
            self.frame(time + i as i64).store((f[0].to_bits() as u64) << 32 | f[1].to_bits() as u64, Relaxed);
        }
        let written = time + input.len() as i64;
        if written > self.end.load(Relaxed) {
            self.end.store(written, Release);
        }
    }

    /// What was written for these sample times; silence where nothing was.
    pub fn read(&self, time: i64, output: &mut [[f32; 2]]) {
        let end = self.end.load(Acquire);
        let start = self.start.load(Acquire).max(end.saturating_sub(FRAMES));
        for (i, f) in output.iter_mut().enumerate() {
            let t = time + i as i64;
            let word = if (start..end).contains(&t) { self.frame(t).load(Relaxed) } else { 0 };
            *f = [f32::from_bits((word >> 32) as u32), f32::from_bits(word as u32)];
        }
    }
}

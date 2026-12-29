//! Turns a strip down while others are heard, such as music while somebody talks.

use crate::effects::{Ducking, GLIDE, gain, keep};
use crate::engine::{MAX_BLOCK, RAMP, bits};
use std::sync::atomic::Ordering::Relaxed;

const STEPS: usize = MAX_BLOCK / RAMP;
/// The highest peak of an input in each step of a block, before its fader
pub(crate) type Heard = [f32; STEPS];

/// The state of a strip's ducking, on the audio thread.
pub(crate) struct Ducked {
    /// Steps in a second
    rate: f32,
    envelope: f32,
    /// Seconds left before it may come back
    held: f32,
    /// In dB
    reduction: f32,
    /// For each step of the block. None while there's nothing to do.
    gains: Option<[f32; STEPS]>,
}

impl Ducked {
    pub fn new(rate: u32) -> Self {
        Self { rate: rate as f32 / RAMP as f32, envelope: 0.0, held: 0.0, reduction: 0.0, gains: None }
    }

    /// What the strip is multiplied by in each step of this block, if it isn't left alone
    pub fn gains(&self) -> Option<&[f32]> {
        self.gains.as_ref().map(|g| &g[..])
    }

    /// `live` are the inputs that have any sound, a bit each.
    pub fn run(&mut self, ducking: &Ducking, heard: &[Heard], live: u64, frames: usize) {
        let on = ducking.on.load(Relaxed);
        let listens = ducking.listens.load(Relaxed);
        if self.gains.is_none() && !on && listens == 0 {
            return;
        }
        let opens = gain(ducking.threshold.get());
        let (range, hold) = (ducking.range.get(), ducking.hold.get() / 1000.0);
        // evenly in dB. Switched off, it comes back at once, but not with a click.
        let down = range / (ducking.attack.get() / 1000.0 * self.rate);
        let release = if on { ducking.release.get() / 1000.0 } else { GLIDE };
        // a range of nothing would never get there
        let up = range.max(1.0) / (release * self.rate);
        // long enough to bridge the dips of a low voice
        let fall = keep(0.015, self.rate);
        let (mut loudest, mut most, mut gains) = (0f32, 0f32, [1.0; STEPS]);
        for (n, gains) in gains[..frames.div_ceil(RAMP)].iter_mut().enumerate() {
            let now = bits(listens & live).map(|i| heard[i][n]).fold(0.0, f32::max);
            loudest = loudest.max(now);
            self.envelope = now.max(self.envelope * fall);
            self.held = if self.envelope >= opens { hold } else { (self.held - 1.0 / self.rate).max(0.0) };
            let wanted = if on && (self.envelope >= opens || self.held > 0.0) { range } else { 0.0 };
            self.reduction = if self.reduction < wanted {
                (self.reduction + down).min(wanted)
            } else {
                // also when it was made to turn down less
                (self.reduction - up).max(wanted)
            };
            most = most.max(self.reduction);
            *gains = gain(-self.reduction);
        }
        if self.envelope < 1e-15 {
            self.envelope = 0.0;
        }
        ducking.add_level(loudest);
        ducking.add_reduction(most);
        self.gains = (on || most > 0.0).then_some(gains);
    }
}

/// Notes how loud an input is in each step, or that it's silent for others.
pub(crate) fn listen(heard: &mut Heard, audio: &[Box<[crate::Frame]>], sounds: bool, frames: usize) {
    for (n, heard) in heard[..frames.div_ceil(RAMP)].iter_mut().enumerate() {
        let step = n * RAMP..((n + 1) * RAMP).min(frames);
        let frames = audio.iter().flat_map(|pair| &pair[step.clone()]);
        let peak = |peak: f32, f: &crate::Frame| peak.max(f[0].abs()).max(f[1].abs());
        *heard = if sounds { frames.fold(0.0, peak) } else { 0.0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::decibels;

    /// The gains of each step, in dB, while input 1 is as loud as `level` says
    fn run(ducking: &Ducking, ducked: &mut Ducked, steps: usize, level: impl Fn(usize) -> f32) -> Vec<f32> {
        let mut heard = vec![[0.0; STEPS]; 2];
        let mut all = vec![];
        for start in (0..steps).step_by(15) {
            (0..15).for_each(|n| heard[1][n] = level(start + n));
            ducked.run(ducking, &heard, 0b10, 15 * RAMP);
            all.extend(ducked.gains().map_or([0.0; 15], |g| std::array::from_fn(|n| decibels(g[n]))));
        }
        all
    }

    #[test]
    fn it_goes_down_stays_and_comes_back_in_the_times_that_were_set() {
        let ducking = Ducking::default();
        ducking.on.store(true, Relaxed);
        ducking.listens.store(0b10, Relaxed);
        [(&ducking.range, 20.0), (&ducking.attack, 100.0), (&ducking.hold, 300.0), (&ducking.release, 500.0)]
            .iter()
            .for_each(|(param, value)| param.set(*value));
        let mut ducked = Ducked::new(48_000);
        // 1500 steps in a second; loud for the first
        let all = run(&ducking, &mut ducked, 4500, |n| if n < 1500 { 0.1 } else { 0.001 });
        let near = |at: usize, db: f32| assert!((all[at] - db).abs() < 0.6, "{} in step {at}, not {db}", all[at]);
        near(75, -10.0);
        near(150, -20.0);
        near(1500 + 440, -20.0);
        // the envelope takes a moment to fall below the threshold
        let back = all[1500..].iter().position(|db| *db > -10.0).unwrap();
        assert!((300 + 250..300 + 330).contains(&(back * 2 / 3)), "{} ms", back * 2 / 3);
        near(4499, 0.0);
        assert!((ducking.take_reduction() - 20.0).abs() < 1e-3);
        assert!((ducking.take_level() - 0.1).abs() < 1e-6);
    }

    #[test]
    fn it_listens_only_to_what_it_should_and_goes_back_when_switched_off() {
        let ducking = Ducking::default();
        ducking.on.store(true, Relaxed);
        ducking.listens.store(0b01, Relaxed);
        let mut ducked = Ducked::new(48_000);
        assert!(run(&ducking, &mut ducked, 300, |_| 0.5).iter().all(|db| *db == 0.0));
        ducking.listens.store(0b11, Relaxed);
        // too quiet
        assert!(run(&ducking, &mut ducked, 300, |_| 0.009).iter().all(|db| *db == 0.0));
        assert_eq!(*run(&ducking, &mut ducked, 300, |_| 0.011).last().unwrap(), decibels(gain(-12.0)));
        ducking.on.store(false, Relaxed);
        let back = run(&ducking, &mut ducked, 300, |_| 0.5);
        assert!(back[2] < -8.0 && back[45] == 0.0, "{} {}", back[2], back[45]);
        assert!(ducked.gains().is_none());
    }
}

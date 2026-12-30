use crate::Frame;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};

/// How much is kept: enough for [`Scope::latest`] to copy a third of a second at 192 kHz before it's written over
const KEPT: usize = 1 << 17;

/// Where a strip's sound can be watched
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Spot {
    /// As it leaves the equalizer
    Equalizer,
    /// After the fader, as the meter shows it
    Level,
}

/// The sound of one strip for a user interface to draw, in one place at a time. Costs nothing while nobody watches.
/// All its pairs of channels are added up to one.
pub struct Scope {
    /// 0 is nowhere
    place: AtomicUsize,
    /// How much was written before the place was chosen
    from: AtomicU64,
    written: AtomicU64,
    /// Both sides of a frame together, so that they can't be of different ones
    frames: Box<[AtomicU64]>,
}

impl Default for Scope {
    fn default() -> Self {
        let frames = (0..KEPT).map(|_| AtomicU64::new(0)).collect();
        Self { place: AtomicUsize::new(0), from: AtomicU64::new(0), written: AtomicU64::new(0), frames }
    }
}

fn number(strip: usize, spot: Spot) -> usize {
    1 + 2 * strip + spot as usize
}

impl Scope {
    /// Chooses what to watch: a strip, inputs first and then buses. What was heard before is forgotten.
    pub fn watch(&self, place: Option<(usize, Spot)>) {
        self.place.store(place.map_or(0, |(strip, spot)| number(strip, spot)), Relaxed);
        self.from.store(self.written.load(Acquire), Relaxed);
    }

    /// Copies the latest sound, oldest first, with silence for what's missing. Gives how much was ever written: while
    /// that stays the same, nothing arrives.
    pub fn latest(&self, out: &mut [Frame]) -> u64 {
        let (written, from) = (self.written.load(Acquire), self.from.load(Relaxed));
        let length = out.len() as u64;
        for (i, frame) in out.iter_mut().enumerate() {
            let at = (written + i as u64).checked_sub(length).filter(|at| *at >= from);
            *frame = at.map_or([0.0; 2], |at| {
                let both = self.frames[at as usize % KEPT].load(Relaxed);
                [f32::from_bits(both as u32), f32::from_bits((both >> 32) as u32)]
            });
        }
        written
    }

    pub(crate) fn watches(&self, strip: usize, spot: Spot) -> bool {
        self.place.load(Relaxed) == number(strip, spot)
    }

    /// Only for the audio thread
    pub(crate) fn add(&self, audio: &[Box<[Frame]>], part: Range<usize>, gain: f32) {
        let mut written = self.written.load(Relaxed);
        for i in part {
            let sum = audio.iter().fold([0.0; 2], |sum, pair| [sum[0] + pair[i][0], sum[1] + pair[i][1]]);
            let [left, right] = sum.map(|s| (s * gain).to_bits() as u64);
            self.frames[written as usize % KEPT].store(left | right << 32, Relaxed);
            written += 1;
        }
        self.written.store(written, Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_latest() {
        let scope = Scope::default();
        let block = |from: usize| -> Vec<Box<[Frame]>> {
            vec![(from..from + 1000).map(|i| [i as f32, -(i as f32)]).collect(), vec![[1.0; 2]; 1000].into()]
        };
        (0..200).for_each(|n| scope.add(&block(n * 1000), 0..1000, 1.0));
        let mut out = [[0.0; 2]; 5];
        assert_eq!(scope.latest(&mut out), 200_000);
        assert_eq!(out, [199_995.0, 199_996.0, 199_997.0, 199_998.0, 199_999.0].map(|x| [x + 1.0, 1.0 - x]));
        // of another place, nothing of before is seen
        scope.watch(Some((3, Spot::Level)));
        assert!(scope.watches(3, Spot::Level) && !scope.watches(3, Spot::Equalizer) && !scope.watches(4, Spot::Level));
        scope.add(&block(0), 10..12, 0.5);
        scope.latest(&mut out);
        assert_eq!(out, [[0.0; 2], [0.0; 2], [0.0; 2], [5.5, -4.5], [6.0, -5.0]]);
        scope.watch(None);
        assert!(!scope.watches(3, Spot::Level));
    }
}

//! A bus can play later, as a whole and each of its channels: to fit a video, or for speakers further away. It's the
//! last thing on the way out of it.

use crate::effects::Param;
use crate::{CHANNELS, Frame, MAX_BLOCK, PAIRS};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// How much later a bus plays, in milliseconds.
pub struct Lag {
    /// It needs a [`Line`], and until that's there nothing is later
    pub on: AtomicBool,
    pub all: Param,
    /// More for single channels
    pub channels: [Param; CHANNELS],
}

impl Default for Lag {
    fn default() -> Self {
        Self {
            on: AtomicBool::new(false),
            all: Param::new(0.0, 0.0..=Self::MOST),
            channels: std::array::from_fn(|_| Param::new(0.0, 0.0..=Self::MOST_MORE)),
        }
    }
}

impl Lag {
    pub const MOST: f32 = 1000.0;
    pub const MOST_MORE: f32 = 100.0;

    pub fn reset(&self) {
        self.on.store(false, Relaxed);
        self.all.reset();
        self.channels.iter().for_each(Param::reset);
    }
    fn frames(&self, channel: usize, rate: u32) -> usize {
        if !self.on.load(Relaxed) {
            return 0;
        }
        ((self.all.get() + self.channels[channel].get()) as f64 * rate as f64 / 1000.0).round() as usize
    }
}

/// How late a channel is now. It fades from one place in the line to another.
#[derive(Clone, Copy, Default)]
struct Place {
    now: usize,
    next: usize,
    /// Frames until only the next one is heard
    left: usize,
}

/// What a bus played last. Made anywhere but on an audio thread.
pub struct Line {
    rings: [Box<[Frame]>; PAIRS],
    places: [Place; CHANNELS],
    written: usize,
    /// Nothing is known from before
    from: usize,
    pairs: usize,
    rate: u32,
    fade: usize,
}

impl Line {
    pub fn new(rate: u32) -> Self {
        let most = ((Lag::MOST + Lag::MOST_MORE) as f64 * rate as f64 / 1000.0) as usize + 1;
        let length = (most + MAX_BLOCK).next_power_of_two();
        Self {
            // only what's used of them takes memory
            rings: std::array::from_fn(|_| vec![[0.0; 2]; length].into()),
            places: Default::default(),
            written: 0,
            from: 0,
            pairs: 0,
            rate,
            fade: rate as usize / 50,
        }
    }

    pub(crate) fn restart(&mut self) {
        self.from = self.written;
        self.places = Default::default();
    }

    /// Makes the first `frames` of each pair play later.
    pub(crate) fn run(&mut self, lag: &Lag, audio: &mut [Box<[Frame]>], frames: usize) {
        if self.pairs != audio.len() {
            self.restart();
            self.pairs = audio.len();
        }
        let (start, from, fade) = (self.written, self.from, self.fade);
        self.written += frames;
        for (p, pair) in audio.iter_mut().enumerate() {
            let ring = &mut self.rings[p];
            let mask = ring.len() - 1;
            let pair = &mut pair[..frames];
            for (i, frame) in pair.iter().enumerate() {
                ring[(start + i) & mask] = *frame;
            }
            for side in 0..2 {
                let place = &mut self.places[2 * p + side];
                let wanted = lag.frames(2 * p + side, self.rate);
                if *place == Place::default() && wanted == 0 {
                    continue;
                }
                let at = |i: usize, late: usize| {
                    let at = (start + i).checked_sub(late).filter(|at| *at >= from);
                    at.map_or(0.0, |at| ring[at & mask][side])
                };
                for (i, frame) in pair.iter_mut().enumerate() {
                    if place.left == 0 && place.now != wanted {
                        (place.next, place.left) = (wanted, fade);
                    }
                    let mut sound = at(i, place.now);
                    if place.left > 0 {
                        place.left -= 1;
                        sound += (at(i, place.next) - sound) * (1.0 - place.left as f32 / fade as f32);
                        if place.left == 0 {
                            *place = Place { now: place.next, next: 0, left: 0 };
                        }
                    }
                    frame[side] = sound;
                }
            }
        }
    }
}

impl PartialEq for Place {
    fn eq(&self, other: &Self) -> bool {
        (self.now, self.left) == (other.now, other.left)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(line: &mut Line, lag: &Lag, input: &[Frame], pairs: usize) -> Vec<Vec<Frame>> {
        let mut out = vec![vec![]; pairs];
        for block in input.chunks(480) {
            let mut audio: Vec<Box<[Frame]>> = vec![block.into(); pairs];
            line.run(lag, &mut audio, block.len());
            out.iter_mut().zip(audio).for_each(|(out, pair)| out.extend(pair));
        }
        out
    }
    fn counted(frames: usize) -> Vec<Frame> {
        (1..=frames).map(|i| [i as f32, -(i as f32)]).collect()
    }

    #[test]
    fn each_channel_is_as_late_as_wanted() {
        let (lag, mut line) = (Lag::default(), Line::new(48_000));
        let input = counted(120_000);
        assert_eq!(play(&mut line, &lag, &input[..4800], 2), [&input[..4800], &input[..4800]], "off changes nothing");
        lag.all.set(1000.0);
        lag.channels[3].set(100.0);
        assert_eq!(play(&mut line, &lag, &input[..480], 2)[0], &input[..480], "still off");
        let (lag, mut line) = (lag, Line::new(48_000));
        lag.on.store(true, Relaxed);
        let out = play(&mut line, &lag, &input, 2);
        // the fade at first is from what there is to silence
        assert!(out[0][960..48_000].iter().all(|f| *f == [0.0; 2]));
        assert_eq!(out[0][48_000..], input[..72_000]);
        assert!(
            out[1][52_800..]
                .iter()
                .zip(&input)
                .enumerate()
                .all(|(i, (out, x))| { (out[0], out[1]) == (input[i + 4800][0], x[1]) })
        );
    }

    #[test]
    fn changes_do_not_click() {
        let (lag, mut line) = (Lag::default(), Line::new(48_000));
        let tone = |i: usize| (i as f32 * std::f32::consts::TAU * 200.0 / 48_000.0).sin();
        let input: Vec<Frame> = (0..4800).map(|i| [tone(i); 2]).collect();
        lag.on.store(true, Relaxed);
        let mut all = vec![];
        for late in [0.0, 12.3, 500.0, 0.0] {
            lag.all.set(late);
            all.extend(play(&mut line, &lag, &input, 1).remove(0));
        }
        lag.on.store(false, Relaxed);
        all.extend(play(&mut line, &lag, &input, 1).remove(0));
        // 200 Hz are whole periods in each part
        let most = all.windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0, f32::max);
        assert!(most < 0.03, "{most}");
        assert_eq!(all[all.len() - 1000..], input[3800..], "nothing is left of it");
    }

    #[test]
    fn other_channels_start_with_silence() {
        let (lag, mut line) = (Lag::default(), Line::new(48_000));
        lag.all.set(10.0);
        lag.on.store(true, Relaxed);
        play(&mut line, &lag, &counted(48_000), 1);
        let out = play(&mut line, &lag, &vec![[0.0; 2]; 4800], 2);
        assert!(out.iter().flatten().all(|f| *f == [0.0; 2]));
    }
}

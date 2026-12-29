//! What a player has to play, each frame at its time on the server's clock.

use crate::time::Clock;
use busmix_engine::Frame;
use std::collections::VecDeque;

/// Of all sound that comes and goes
pub const RATE: u32 = 48_000;
/// Closer than this to the right time, the link to the engine does the rest: it plays a little faster or slower.
const NEAR_NS: f64 = 5e6;
/// The same while nothing is heard
const SILENT_NS: f64 = 1e5;
/// Much more than any server sends ahead
const MOST: usize = 60 * RATE as usize;
/// What a sound that breaks off is multiplied by in each frame. After 5 ms, nothing is left.
const FADE_OUT: f32 = 0.97;
const FADE_IN: f32 = 1.0 / 240.0;

struct Chunk {
    start: i64,
    frames: Vec<Frame>,
}

impl Chunk {
    fn end(&self) -> i64 {
        self.start + self.frames.len() as i64
    }
}

#[derive(Default)]
pub(crate) struct Timeline {
    /// Whose sound and clock this is
    pub connection: u64,
    pub clock: Clock,
    /// How much earlier everything has to be played, in milliseconds
    pub delay: u32,
    chunks: VecDeque<Chunk>,
    waiting: usize,
    /// Where the last chunk ended: the time in microseconds, and the frame
    end: Option<(f64, i64)>,
    /// The next frame
    position: i64,
    fade: f32,
    last: Frame,
    /// What's left of a sound that broke off
    tail: Frame,
    /// Frames that weren't there though others came later
    pub missing: u64,
    /// The next block follows no other
    begins: bool,
}

fn frame(us: f64) -> f64 {
    us * RATE as f64 / 1e6
}
fn us(frame: i64) -> f64 {
    frame as f64 * 1e6 / RATE as f64
}

impl Timeline {
    /// Takes sound that's to be heard from a time on the server's clock.
    pub fn add(&mut self, at: i64, frames: Vec<Frame>) {
        // no clock shows more
        if at.unsigned_abs() >= 1 << 52 || frames.is_empty() || self.waiting + frames.len() > MOST {
            return;
        }
        let at = at as f64;
        // times are rounded, but what follows without a gap has to stay that way
        let follows = self.end.filter(|(end, _)| frame(at - end).abs() < 1.0);
        let (at, start) = follows.unwrap_or((at, frame(at).round() as i64));
        self.end = Some((at + us(frames.len() as i64), start + frames.len() as i64));
        let mut chunk = Chunk { start, frames };
        let from = self.chunks.back().map_or(self.position, |c| c.end().max(self.position));
        if chunk.start < from {
            chunk.frames.drain(..chunk.frames.len().min((from - chunk.start) as usize));
            chunk.start = from;
        }
        if !chunk.frames.is_empty() {
            self.waiting += chunk.frames.len();
            self.chunks.push_back(chunk);
        }
    }

    /// Forgets what's waiting, or only what begins at a time or later.
    pub fn clear(&mut self, from: Option<i64>) {
        // the same rounding as above
        let from = from.map_or(i64::MIN, |from| frame(from as f64).round() as i64 - 1);
        while self.chunks.back().is_some_and(|c| c.start >= from) {
            self.waiting -= self.chunks.pop_back().map_or(0, |c| c.frames.len());
        }
        self.end = None;
    }

    /// Another server has another clock.
    pub fn restart(&mut self, connection: u64) {
        self.connection = connection;
        self.clear(None);
        self.clock = Clock::default();
    }

    /// The next block follows no other, so that nothing has to be gradual.
    pub fn begin(&mut self) {
        (self.begins, self.fade, self.tail) = (true, 0.0, [0.0; 2]);
        self.last = [0.0; 2];
    }

    /// When the next block, with so many frames, has to leave, in nanoseconds of our clock: the first that comes after it
    /// is heard `latency` later. `last` is what this was for the block before.
    pub fn when(&mut self, frames: usize, last: f64, latency: f64) -> f64 {
        let next = last + frames as f64 * 1e9 / RATE as f64;
        let latency = latency + self.delay as f64 * 1e6;
        let due = |s: &Self| s.clock.here(us(s.position + frames as i64)) * 1e3 - latency;
        let heard = self.fade > 0.0 || self.chunks.front().is_some_and(|c| c.start < self.position + frames as i64);
        let far = (due(self) - next).abs() > if heard { NEAR_NS } else { SILENT_NS };
        if std::mem::take(&mut self.begins) || far {
            let end = frame(self.clock.there((next + latency) / 1e3)).round() as i64;
            self.position = end - frames as i64;
            self.break_off();
        }
        due(self)
    }

    fn break_off(&mut self) {
        (0..2).for_each(|c| self.tail[c] += self.last[c]);
        (self.last, self.fade) = ([0.0; 2], 0.0);
    }

    /// Fills the next block.
    pub fn play(&mut self, out: &mut [Frame]) {
        for out in out {
            while self.chunks.front().is_some_and(|c| c.end() <= self.position) {
                self.waiting -= self.chunks.pop_front().map_or(0, |c| c.frames.len());
            }
            let first = self.chunks.front();
            if let Some(chunk) = first.filter(|c| c.start <= self.position) {
                self.fade = (self.fade + FADE_IN).min(1.0);
                self.last = chunk.frames[(self.position - chunk.start) as usize].map(|s| s * self.fade);
            } else {
                self.missing += (self.fade > 0.0 && first.is_some()) as u64;
                self.break_off();
            }
            *out = [0, 1].map(|c| self.last[c] + self.tail[c]);
            self.tail = self.tail.map(|s| if s.abs() < 1e-6 { 0.0 } else { s * FADE_OUT });
            self.position += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::Measured;

    const BLOCK: usize = 480;

    /// With a server whose clock is 1000 s ahead
    fn timeline() -> Timeline {
        let mut t = Timeline::default();
        t.clock.learn(Measured::new([0, 1_000_000_001, 1_000_000_001, 2]));
        t
    }
    fn ramp(from: usize, count: usize) -> Vec<Frame> {
        (from..from + count).map(|i| [i as f32, -(i as f32)]).collect()
    }
    /// The next blocks, with the time each first frame is heard, in microseconds
    fn run(t: &mut Timeline, at: &mut f64, blocks: usize) -> Vec<(f64, Frame)> {
        let mut all = vec![];
        for _ in 0..blocks {
            *at = t.when(BLOCK, *at, 30e6);
            let mut block = [[0.0; 2]; BLOCK];
            t.play(&mut block);
            let first = *at + 30e6 - BLOCK as f64 * 1e9 / RATE as f64;
            all.extend(block.iter().enumerate().map(|(i, f)| (first / 1e3 + us(i as i64), *f)));
        }
        all
    }

    #[test]
    fn each_frame_is_heard_at_its_time() {
        let mut t = timeline();
        let mut at = 1e9;
        run(&mut t, &mut at, 1);
        // 1024 frames don't take whole microseconds
        for i in 0..20 {
            t.add(1_001_100_000 + (i * 1024) as i64 * 1_000_000 / 48_000, ramp(1 + i * 1024, 1024));
        }
        let heard = run(&mut t, &mut at, 60);
        let first = heard.iter().position(|h| h.1 != [0.0; 2]).unwrap();
        assert!((heard[first].0 - 1_100_000.0).abs() < 11.0, "{}", heard[first].0);
        // none is missing or comes twice, after fading in
        for i in 240..20 * 1024 {
            assert_eq!(heard[first + i].1, [(i + 1) as f32, -((i + 1) as f32)], "{i}");
        }
        assert_eq!((t.missing, t.chunks.is_empty(), t.waiting), (0, true, 0));
        assert_eq!(heard.last().unwrap().1, [0.0; 2]);
    }

    #[test]
    fn late_sound_is_dropped_and_gaps_are_smooth() {
        let mut t = timeline();
        let mut at = 1e9;
        run(&mut t, &mut at, 1);
        // now it's 1.04 s
        t.add(1_001_000_000, vec![[1.0; 2]; 960]);
        assert!(t.chunks.is_empty());
        t.add(1_001_030_000, vec![[1.0; 2]; 960]);
        t.add(1_001_070_000, vec![[1.0; 2]; 960]);
        let heard = run(&mut t, &mut at, 6);
        let most = heard.windows(2).map(|w| (w[1].1[0] - w[0].1[0]).abs()).fold(0.0, f32::max);
        assert!(most < 0.04 && heard.iter().any(|h| h.1[0] == 1.0), "{most}");
        assert_eq!(t.missing, 1);
    }

    #[test]
    fn a_part_can_be_replaced() {
        let mut t = timeline();
        let mut at = 1e9;
        run(&mut t, &mut at, 1);
        (0..5).for_each(|i| t.add(1_001_100_000 + i * 20_000, vec![[1.0; 2]; 960]));
        t.clear(Some(1_001_140_000));
        t.add(1_001_140_000, vec![[2.0; 2]; 960]);
        let heard = run(&mut t, &mut at, 20);
        let count = |v: f32| heard.iter().filter(|h| h.1[0] == v).count();
        // the last one is held once before it fades
        assert_eq!((count(2.0), t.missing), (961, 0));
        assert!((1920 - 240..1920).contains(&count(1.0)));
        t.add(1_005_000_000, vec![[1.0; 2]; 960]);
        t.clear(None);
        assert_eq!((t.chunks.is_empty(), t.waiting), (true, 0));
    }

    #[test]
    fn the_first_block_is_exact() {
        let mut t = timeline();
        let mut at = 1e9;
        run(&mut t, &mut at, 1);
        t.add(1_001_030_000, vec![[1.0; 2]; 48_000]);
        run(&mut t, &mut at, 10);
        // the latency differs by less than what's gradual otherwise
        t.begin();
        let next = t.when(BLOCK, at, 26e6);
        assert!((next - at - 10e6).abs() < 11e3, "{}", next - at);
    }

    #[test]
    fn small_changes_of_the_clock_dont_move_the_sound() {
        let mut t = timeline();
        let mut at = 1e9;
        run(&mut t, &mut at, 1);
        t.add(1_001_050_000, vec![[1.0; 2]; 48_000]);
        run(&mut t, &mut at, 10);
        let (before, position) = (at, t.position);
        // the block leaves 2 ms later, and nothing is skipped
        t.delay = 0;
        at = t.when(BLOCK, at, 28e6);
        assert_eq!(t.position, position);
        assert!((at - before - 12e6).abs() < 1e3);
        // a large one is made up for at once
        t.delay = 100;
        let next = t.when(BLOCK, at, 28e6);
        assert!((next - at - 10e6).abs() < 11e3 && t.position > position + 4000);
    }
}

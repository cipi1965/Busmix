//! Puts packets back in order, and at the sender's pace.
//!
//! Packets come late by different times, and often several at once. Those that took least show when the sender really
//! made its sound. Each packet is played a fixed delay after that, whenever it came, or left out if it isn't there by
//! then: what follows gets even blocks with exact times, as from a device.

use busmix_engine::Frame;
use std::collections::VecDeque;

const SECOND: f64 = 1e9;
const MS: f64 = 1e6;
/// How long the packets that took least are remembered, at least
const WINDOW: f64 = 2.0 * SECOND;
/// Steps of the clock that are left to what follows, as they can be made up for by playing a bit faster
const SMALL: f64 = 5.0 * MS;
/// How fast the clock follows small ones
const SLEW: f64 = 0.002;
/// The same between blocks
const SLACK: f64 = 3.0 * MS;
/// Packets that are earlier or later than this belong to a sender that began again
const FAR: f64 = 300.0 * MS;
/// Without packets for this long, the sender has stopped
const STOPPED: f64 = 100.0 * MS;
/// Frames it takes to be as loud as before after something was missing
const FADE: usize = 64;

struct Entry {
    frames: usize,
    /// None while it isn't there
    sound: Option<Vec<Frame>>,
}

pub struct Timeline {
    /// Nanoseconds for a frame
    frame: f64,
    pairs: usize,
    /// What's next, without gaps: what's missing has an empty place
    queue: VecDeque<Entry>,
    /// Whether the sender sends
    runs: bool,
    /// The number of the packet at the front of the queue
    first: u32,
    /// Where that begins, in frames since the sender began
    played: u64,
    /// When the sender's first frame would have come if every packet took as little as the quickest
    begin: f64,
    /// The least of that in this window, and in the last one
    least: [f64; 2],
    turned: f64,
    arrived: f64,
    /// Until when there is sound already
    clock: f64,
    /// Frames in a packet
    usual: usize,
    last: Vec<Frame>,
    faded: usize,
    /// Left out since the last one that was there: only lost if the sender goes on
    missing: u32,
    lost: u64,
    out: Vec<Frame>,
}

impl Timeline {
    pub fn new(rate: u32, pairs: usize, now: u64) -> Self {
        Self {
            frame: SECOND / rate as f64,
            pairs,
            queue: VecDeque::new(),
            runs: false,
            first: 0,
            played: 0,
            begin: 0.0,
            least: [f64::INFINITY; 2],
            turned: 0.0,
            arrived: 0.0,
            clock: now as f64,
            usual: (rate as usize / 200).max(1),
            last: vec![[0.0; 2]; pairs],
            faded: 0,
            missing: 0,
            lost: 0,
            out: vec![],
        }
    }
    /// Packets that weren't there in time
    pub fn lost(&self) -> u64 {
        self.lost
    }

    /// Takes a packet that came at `at`, with all pairs of its frames one after the other.
    pub fn arrive(&mut self, number: u32, sound: Vec<Frame>, at: u64, delay: f64) {
        let (at, frames) = (at as f64, sound.len() / self.pairs);
        if frames == 0 {
            return;
        }
        let ahead = number.wrapping_sub(self.first) as i32 as f64;
        // roughly, as packets can have different sizes
        let expected = self.begin + (self.played as f64 + (ahead + 1.0) * self.usual as f64) * self.frame;
        if !self.runs || (at - expected).abs() > delay + FAR {
            self.queue.clear();
            (self.runs, self.first, self.played, self.missing) = (true, number, 0, 0);
            self.begin = at - frames as f64 * self.frame;
            (self.least, self.turned) = ([f64::INFINITY; 2], at);
        } else if ahead < 0.0 {
            // too late: it was left out
            return;
        }
        self.usual = frames;
        let index = number.wrapping_sub(self.first) as usize;
        while self.queue.len() <= index {
            self.queue.push_back(Entry { frames, sound: None });
        }
        if self.queue[index].sound.is_some() {
            return;
        }
        self.queue[index] = Entry { frames, sound: Some(sound) };
        let end = self.played + self.queue.iter().take(index + 1).map(|e| e.frames as u64).sum::<u64>();
        self.follow(at - end as f64 * self.frame, at);
    }

    /// Learns from a packet when the sender began.
    fn follow(&mut self, begin: f64, at: f64) {
        if at - self.turned > WINDOW {
            (self.least, self.turned) = ([f64::INFINITY, self.least[0]], at);
        }
        self.least[0] = self.least[0].min(begin);
        let step = self.least[0].min(self.least[1]) - self.begin;
        let most = (at - self.arrived).max(0.0) * SLEW;
        self.begin += if step.abs() > SMALL { step } else { step.clamp(-most, most) };
        self.arrived = at;
    }

    /// When what's next begins
    fn starts(&self, delay: f64) -> f64 {
        self.begin + self.played as f64 * self.frame + delay
    }
    /// How many frames are silent before that
    fn gap(&self, delay: f64) -> Option<usize> {
        if !self.runs {
            return Some(self.usual);
        }
        let gap = self.starts(delay) - self.clock;
        (gap > SLACK).then(|| ((gap / self.frame) as usize).clamp(1, self.usual))
    }

    /// When there will be something to play
    pub fn due(&self, delay: f64) -> u64 {
        let frames = self.queue.front().map_or(self.usual, |e| e.frames);
        let due = match self.gap(delay) {
            Some(gap) => self.clock + gap as f64 * self.frame,
            None => self.starts(delay) + frames as f64 * self.frame,
        };
        due.max(0.0) as u64
    }

    /// Gives `push` everything that's due, with the time at which each block was complete.
    pub fn play(&mut self, now: u64, delay: f64, mut push: impl FnMut(&[Frame], u64)) {
        if now as f64 - self.clock > FAR {
            // the computer slept: don't make up for all of it
            (self.clock, self.runs) = (now as f64, false);
            self.queue.clear();
        }
        while self.due(delay) <= now {
            if let Some(gap) = self.gap(delay) {
                self.fade_out(gap);
                self.clock += gap as f64 * self.frame;
                push(&self.out, self.clock as u64);
                continue;
            }
            let starts = self.starts(delay);
            let Entry { frames, sound } = self.queue.pop_front().unwrap_or(Entry { frames: self.usual, sound: None });
            self.first = self.first.wrapping_add(1);
            self.played += frames as u64;
            // the clock went back, or the delay is shorter now
            let over = self.clock - starts;
            let skipped = if over > SLACK { ((over / self.frame) as usize).min(frames) } else { 0 };
            if skipped > 0 {
                self.faded = 0;
            }
            if let Some(sound) = sound {
                self.lost += std::mem::take(&mut self.missing) as u64;
                self.fade_in(&sound[skipped * self.pairs..]);
            } else {
                self.missing += 1;
                self.fade_out(frames - skipped);
                if self.queue.is_empty() && (self.missing as usize * frames) as f64 * self.frame > STOPPED {
                    self.runs = false;
                }
            }
            if skipped < frames {
                self.clock = starts + frames as f64 * self.frame;
                push(&self.out, self.clock as u64);
            }
        }
    }

    fn fade_in(&mut self, sound: &[Frame]) {
        self.out.clear();
        for frame in sound.chunks_exact(self.pairs) {
            self.faded = (self.faded + 1).min(FADE);
            let gain = self.faded as f32 / FADE as f32;
            self.out.extend(frame.iter().map(|f| f.map(|s| s * gain)));
        }
        let end = self.out.len();
        if end > 0 {
            self.last.copy_from_slice(&self.out[end - self.pairs..]);
        }
    }
    /// Lets the last sample die away instead of stopping dead, which would click.
    fn fade_out(&mut self, frames: usize) {
        self.out.clear();
        self.faded = 0;
        for _ in 0..frames {
            self.last.iter_mut().for_each(|f| *f = f.map(|s| if s.abs() < 1e-6 { 0.0 } else { s * 0.98 }));
            self.out.extend(&self.last);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const PACKET: usize = 240;
    /// How long that is
    const LONG: u64 = 5_000_000;
    const DELAY: f64 = 20.0 * MS;

    /// Sounds that count their frames, so that it shows what's missing.
    fn sound(number: u32) -> Vec<Frame> {
        (0..PACKET).map(|i| [(number as usize * PACKET + i + 1) as f32; 2]).collect()
    }

    struct Rig {
        line: Timeline,
        now: u64,
        blocks: Vec<(Vec<f32>, u64)>,
    }
    impl Rig {
        fn new() -> Self {
            Self { line: Timeline::new(RATE, 1, 0), now: 0, blocks: vec![] }
        }
        fn until(&mut self, now: u64, delay: f64) {
            // the thread wakes up when something is due, or a packet comes
            while self.line.due(delay) <= now {
                self.now = self.line.due(delay).max(self.now);
                self.line.play(self.now, delay, |b, at| self.blocks.push((b.iter().map(|f| f[0]).collect(), at)));
            }
            self.now = now;
        }
        /// Packets with when they come, in that order.
        fn run(&mut self, packets: impl IntoIterator<Item = (u32, u64)>) {
            for (number, at) in packets {
                self.until(at, DELAY);
                self.line.arrive(number, sound(number), at, DELAY);
            }
        }
        /// What came out unchanged: whole frames of the sender, but for those that were faded
        fn heard(&self) -> Vec<u32> {
            let all = self.blocks.iter().filter(|(b, _)| b.len() == PACKET && b[PACKET - 1].fract() == 0.0);
            let last = all.map(|(b, _)| b[PACKET - 1] as usize).filter(|l| *l > 0 && l % PACKET == 0);
            last.map(|l| (l / PACKET - 1) as u32).collect()
        }
        /// Blocks must follow one another without a gap, or what's behind has to guess.
        fn check_times(&self, tolerance: f64) {
            for pair in self.blocks.windows(2) {
                let (block, at) = &pair[1];
                let expected = pair[0].1 as f64 + block.len() as f64 * SECOND / RATE as f64;
                assert!((*at as f64 - expected).abs() <= tolerance, "{expected} {at}");
            }
        }
    }
    /// When a packet is sent
    fn sent(number: u32) -> u64 {
        1_000_000_000 + number as u64 * LONG
    }

    #[test]
    fn packets_that_come_unevenly_are_played_evenly() {
        let mut rig = Rig::new();
        // late by up to 15 ms, in no order that repeats soon
        let late = |n: u32| (n.wrapping_mul(2_654_435_761) >> 28) as u64 * 1_000_000;
        let mut packets: Vec<_> = (0..2000).map(|n| (n, sent(n) + late(n))).collect();
        packets.sort_by_key(|p| p.1);
        assert!(packets.windows(2).any(|p| p[0].0 > p[1].0), "some overtake others");
        rig.run(packets);
        assert_eq!(rig.line.lost(), 0);
        let heard = rig.heard();
        assert!(heard.len() > 1980, "{}", heard.len());
        assert!(heard.windows(2).all(|n| n[1] == n[0] + 1));
        // once the quickest are known, a packet is heard exactly the delay after it was sent
        let (block, at) = rig.blocks.iter().rev().find(|(b, _)| b[PACKET - 1] > 0.0).unwrap();
        let number = (block[PACKET - 1] as usize / PACKET - 1) as u32;
        assert!((*at as f64 - sent(number) as f64 - DELAY).abs() < 0.3 * MS);
    }

    #[test]
    fn what_is_lost_or_too_late_is_a_short_gap() {
        let mut rig = Rig::new();
        let packets = (0..400).filter(|n| !(100..103).contains(n)).map(|n| (n, sent(n)));
        // one comes when it should have been heard long ago, and one comes twice
        let packets = packets.flat_map(|(n, at)| match n {
            200 => vec![],
            209 => vec![(209, at), (200, at)],
            300 => vec![(300, at), (300, at)],
            _ => vec![(n, at)],
        });
        rig.run(packets);
        assert_eq!(rig.line.lost(), 4);
        let heard = rig.heard();
        assert!([100, 101, 102, 200].iter().all(|n| !heard.contains(n)));
        assert!([99, 103, 199, 201, 300, 301].iter().all(|n| heard.iter().filter(|h| *h == n).count() == 1));
        rig.check_times(SLACK);
        // it dies away, and comes back without a click
        let gap = rig.blocks.iter().position(|(b, _)| b[PACKET - 1] == (100 * PACKET) as f32).unwrap() + 1;
        assert!(rig.blocks[gap].0.windows(2).all(|s| s[1] <= s[0]) && rig.blocks[gap].0[PACKET - 1] < 300.0);
        assert!(rig.blocks[gap + 3].0[0] < 1000.0);
    }

    #[test]
    fn several_packets_at_once_are_no_problem() {
        // Voicemeeter sends a block of its own in two or more
        let mut rig = Rig::new();
        rig.run((0..800).map(|n| (n, sent(n | 1))));
        assert_eq!(rig.line.lost(), 0);
        assert!(rig.heard().len() > 780);
    }

    #[test]
    fn it_follows_the_senders_clock() {
        // much more than real ones differ
        for ppm in [-300i64, 300] {
            let mut rig = Rig::new();
            let at = |n: u32| (sent(n) as i64 + n as i64 * LONG as i64 * ppm / 1_000_000) as u64;
            rig.run((0..24_000).map(|n| (n, at(n))));
            assert_eq!(rig.line.lost(), 0, "{ppm}");
            let (block, last) = rig.blocks.iter().rev().find(|(b, _)| b[PACKET - 1] > 0.0).unwrap();
            // counting so far loses whole numbers in 32 bits, but not packets
            let number = (block[PACKET - 1] as f64 / PACKET as f64 - 1.0).round() as u32;
            let off = *last as f64 - at(number) as f64 - DELAY;
            assert!(off.abs() < 2.0 * MS, "{ppm}: {off}");
            rig.check_times(SLACK);
        }
    }

    #[test]
    fn a_sender_can_stop_and_begin_again() {
        let mut rig = Rig::new();
        rig.run((0..200).map(|n| (n, sent(n))));
        // it counts from the start again, and at another time between packets
        rig.run((0..200).map(|n| (n, sent(1000 + n) + 1_700_000)));
        let paused = rig.line.lost();
        // this time without a pause
        rig.run((5000..5200).map(|n| (n, sent(1200 + n - 5000))));
        assert_eq!((paused, rig.line.lost()), (0, 0));
        let heard = rig.heard();
        assert!(heard.iter().filter(|n| **n < 200).count() > 380, "{}", heard.len());
        assert!(heard.iter().filter(|n| **n >= 5000).count() > 180);
        // in between there's silence, not nothing
        rig.check_times(SLACK);
        // the numbers begin again after the last one there is
        let mut rig = Rig::new();
        rig.line.arrive(u32::MAX, vec![[1.0; 2]; PACKET], sent(0), DELAY);
        rig.line.arrive(0, vec![[1.0; 2]; PACKET], sent(1), DELAY);
        assert_eq!((rig.line.queue.len(), rig.line.first), (2, u32::MAX));
    }

    #[test]
    fn the_delay_can_be_changed_while_it_plays() {
        let mut rig = Rig::new();
        for n in 0..900 {
            let delay = [20.0, 60.0, 10.0][n as usize / 300] * MS;
            rig.until(sent(n), delay);
            rig.line.arrive(n, sound(n), sent(n), delay);
            if n % 300 == 299 {
                let (block, at) = rig.blocks.iter().rev().find(|(b, _)| b[PACKET - 1] > 0.0).unwrap();
                let number = (block[PACKET - 1] as usize / PACKET - 1) as u32;
                assert!((*at as f64 - sent(number) as f64 - delay).abs() < 1.0 * MS, "{n}");
            }
        }
        assert_eq!(rig.line.lost(), 0);
        rig.check_times(SLACK);
    }

    #[test]
    fn it_goes_on_after_the_computer_slept() {
        let mut rig = Rig::new();
        rig.run((0..100).map(|n| (n, sent(n))));
        let before = rig.blocks.len();
        let later = sent(1_000_000);
        rig.line.play(later, DELAY, |b, at| rig.blocks.push((b.iter().map(|f| f[0]).collect(), at)));
        assert!(rig.blocks.len() <= before + 1);
        rig.now = later;
        rig.run((100..200).map(|n| (n, later + (n as u64 - 99) * LONG)));
        assert!(rig.heard().contains(&150));
    }
}

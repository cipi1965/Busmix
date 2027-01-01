//! How loud a strip is to people, in LUFS, as ITU-R BS.1770 and EBU R 128 say. The audio thread weighs the sound in steps
//! of a tenth of a second, and [`Loudness`] works out the rest from those anywhere else.

use crate::engine::RAMP;
use crate::{Frame, PAIRS, STRIPS};
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};

/// In a second
const STEPS: usize = 10;
/// How many steps wait to be read: nobody may look away for longer than that
const KEPT: usize = 256;
/// The samples that one between two others is made of
const TAPS: usize = 12;
/// What's quieter than this never counts
const GATE: f32 = -70.0;

/// The steps of a strip. They only come while it's on, and cost nothing otherwise.
pub struct Steps {
    on: AtomicBool,
    /// 0 is none
    target: AtomicU32,
    written: AtomicU64,
    /// The mean power and the highest true peak of each
    steps: [AtomicU64; KEPT],
}

impl Default for Steps {
    fn default() -> Self {
        let steps = std::array::from_fn(|_| AtomicU64::new(0));
        Self { on: AtomicBool::new(false), target: AtomicU32::new(0), written: AtomicU64::new(0), steps }
    }
}

impl Steps {
    pub fn set_on(&self, on: bool) {
        self.on.store(on, Relaxed);
    }
    pub fn is_on(&self) -> bool {
        self.on.load(Relaxed)
    }
    /// How loud it should be, in LUFS. Nothing goes by it but those who show it.
    pub fn set_target(&self, lufs: Option<f32>) {
        self.target.store(lufs.unwrap_or(0.0).to_bits(), Relaxed);
    }
    pub fn target(&self) -> Option<f32> {
        Some(f32::from_bits(self.target.load(Relaxed))).filter(|t| *t < 0.0)
    }
    pub(crate) fn reset(&self) {
        self.set_on(false);
        self.set_target(None);
    }
    /// Only for the audio thread
    fn add(&self, power: f32, peak: f32) {
        let written = self.written.load(Relaxed);
        self.steps[written as usize % KEPT].store(power.to_bits() as u64 | (peak.to_bits() as u64) << 32, Relaxed);
        self.written.store(written + 1, Release);
    }
}

/// How much each channel counts, by the pairs there are: the surrounds at the sides more, and the LFE not at all
fn weights(pairs: usize) -> [[f64; 2]; PAIRS] {
    const SIDES: [f64; 2] = [1.41; 2];
    match pairs {
        3 => [[1.0; 2], [1.0, 0.0], SIDES, [0.0; 2]],
        // where the sides are, before or after the back, is the system's choice
        4 if cfg!(windows) => [[1.0; 2], [1.0, 0.0], [1.0; 2], SIDES],
        4 => [[1.0; 2], [1.0, 0.0], SIDES, [1.0; 2]],
        _ => [[1.0; 2]; PAIRS],
    }
}

/// A filter's numbers: of what comes in, and of what went out
#[derive(Clone, Copy)]
struct Section([f64; 3], [f64; 2]);

impl Section {
    /// What the head does to high notes
    fn shelf(rate: f64) -> Self {
        let (hz, db, q) = (1681.974450955533, 3.999843853973347, 0.7071752369554196);
        let k = (std::f64::consts::PI * hz / rate).tan();
        let high = 10f64.powf(db / 20.0);
        let band = high.powf(0.4996667741545416);
        let all = 1.0 + k / q + k * k;
        let input = [high + band * k / q + k * k, 2.0 * (k * k - high), high - band * k / q + k * k];
        Self(input.map(|x| x / all), [2.0 * (k * k - 1.0) / all, (1.0 - k / q + k * k) / all])
    }
    /// Low notes count less
    fn cut(rate: f64) -> Self {
        let (hz, q) = (38.13547087602444, 0.5003270373238773);
        let k = (std::f64::consts::PI * hz / rate).tan();
        let all = 1.0 + k / q + k * k;
        Self([1.0, -2.0, 1.0], [2.0 * (k * k - 1.0) / all, (1.0 - k / q + k * k) / all])
    }
}

#[derive(Clone, Copy, Default)]
struct Pair {
    /// Of both sections
    states: [[[f64; 2]; 2]; 2],
    /// The last samples
    last: [Frame; TAPS - 1],
}

/// Weighs the sound of a strip, on the audio thread.
pub(crate) struct Weighing {
    sections: [Section; 2],
    /// For the samples between two others: a quarter of the way, half and three quarters, or less at high rates
    between: [[f32; TAPS]; 3],
    points: Range<usize>,
    pairs: [Pair; PAIRS],
    gain: Option<f32>,
    power: f64,
    peak: f32,
    done: usize,
    length: usize,
}

impl Weighing {
    pub fn new(rate: u32) -> Self {
        let tap = |part: f64, n: usize| {
            let x = n as f64 - (TAPS / 2 - 1) as f64 - part;
            let window = (std::f64::consts::PI * x / TAPS as f64).cos().powi(2);
            (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) * window
        };
        let between = [0.25, 0.5, 0.75].map(|part| {
            let taps: [f64; TAPS] = std::array::from_fn(|n| tap(part, n));
            let all: f64 = taps.iter().sum();
            taps.map(|t| (t / all) as f32)
        });
        Self {
            sections: [Section::shelf(rate as f64), Section::cut(rate as f64)],
            between,
            points: match rate / 44_100 {
                0..2 => 0..3,
                2..4 => 1..2,
                _ => 0..0,
            },
            pairs: Default::default(),
            gain: None,
            power: 0.0,
            peak: 0.0,
            done: 0,
            length: rate as usize / STEPS,
        }
    }

    /// Nobody wants to know.
    pub fn rest(&mut self) {
        if self.gain.take().is_some() || self.done > 0 {
            (self.pairs, self.power, self.peak, self.done) = (Default::default(), 0.0, 0.0, 0);
        }
    }

    /// Time goes on without any sound.
    pub fn silence(&mut self, steps: &Steps, frames: usize) {
        self.run(steps, &[], 0..frames, 0.0);
    }

    pub fn run(&mut self, steps: &Steps, audio: &[Box<[Frame]>], part: Range<usize>, gain: f32) {
        let weights = weights(audio.len());
        let first = self.gain.replace(gain).unwrap_or(gain);
        let slope = (gain - first) / part.len().max(1) as f32;
        let (begin, mut at) = (part.start, part.start);
        while at < part.end {
            let length = RAMP.min(part.end - at).min(self.length - self.done);
            for ((pair, state), weight) in audio.iter().zip(&mut self.pairs).zip(weights) {
                let mut sound = [[0.0; 2]; TAPS - 1 + RAMP];
                sound[..TAPS - 1].copy_from_slice(&state.last);
                for (i, (to, from)) in sound[TAPS - 1..].iter_mut().zip(&pair[at..at + length]).enumerate() {
                    let gain = first + slope * (at - begin + i + 1) as f32;
                    *to = from.map(|s| s * gain);
                }
                state.last.copy_from_slice(&sound[length..length + TAPS - 1]);
                let mut power = [0.0; 2];
                for frame in &sound[TAPS - 1..][..length] {
                    let mut x = frame.map(f64::from);
                    for (Section(b, a), s) in self.sections.iter().zip(&mut state.states) {
                        for side in 0..2 {
                            let y = b[0] * x[side] + s[0][side];
                            s[0][side] = b[1] * x[side] - a[0] * y + s[1][side];
                            s[1][side] = b[2] * x[side] - a[1] * y;
                            x[side] = y;
                        }
                    }
                    power = [power[0] + x[0] * x[0], power[1] + x[1] * x[1]];
                }
                self.power += power[0] * weight[0] + power[1] * weight[1];
                // what's on its way to nothing would take long to get there
                state
                    .states
                    .as_flattened_mut()
                    .as_flattened_mut()
                    .iter_mut()
                    .filter(|s| s.abs() < 1e-20)
                    .for_each(|s| *s = 0.0);
                let peaks = |peak: f32, f: Frame| peak.max(f[0].abs()).max(f[1].abs());
                self.peak = sound[TAPS - 1..][..length].iter().fold(self.peak, |p, f| peaks(p, *f));
                for taps in &self.between[self.points.clone()] {
                    for near in sound[..TAPS - 1 + length].windows(TAPS) {
                        let add = |sum: Frame, (x, tap): (&Frame, &f32)| [sum[0] + x[0] * tap, sum[1] + x[1] * tap];
                        self.peak = peaks(self.peak, near.iter().zip(taps).fold([0.0; 2], add));
                    }
                }
            }
            at += length;
            self.done += length;
            if self.done == self.length {
                steps.add((self.power / self.length as f64) as f32, self.peak);
                (self.power, self.peak, self.done) = (0.0, 0.0, 0);
            }
        }
    }
}

fn lufs(power: f64) -> f32 {
    (10.0 * power.log10() - 0.691) as f32
}

/// Counts how often it was how loud, in tenths, so that a day takes no more room than a minute.
struct Counts(Vec<(u64, f64)>);

impl Default for Counts {
    fn default() -> Self {
        Self(vec![(0, 0.0); 1000])
    }
}

impl Counts {
    fn add(&mut self, power: f64) {
        let loud = lufs(power);
        if loud > GATE {
            let place = ((loud - GATE) * 10.0) as usize;
            let place = &mut self.0[place.min(999)];
            *place = (place.0 + 1, place.1 + power);
        }
    }
    /// Those that are no more than this below the mean of all
    fn near(&self, below: f32) -> impl Iterator<Item = &(u64, f64)> + Clone {
        let least = mean(self.0.iter()).map_or(0.0, |mean| mean / 10f64.powf(below as f64 / 10.0));
        self.0.iter().filter(move |(n, sum)| *n > 0 && sum / *n as f64 > least)
    }
}

fn mean<'a>(counts: impl Iterator<Item = &'a (u64, f64)>) -> Option<f64> {
    let (n, sum) = counts.fold((0, 0.0), |(n, sum), c| (n + c.0, sum + c.1));
    (n > 0).then(|| sum / n as f64)
}

/// What was measured. Levels are in LUFS, and none if it was silent or too short.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Measured {
    /// Whether it still goes on
    pub on: bool,
    pub seconds: f32,
    /// Of the last 0.4 s and 3 s, whether it's on or not
    pub momentary: Option<f32>,
    pub short: Option<f32>,
    /// Of all of it
    pub integrated: Option<f32>,
    /// Between its quiet and its loud parts, in LU
    pub range: Option<f32>,
    /// The highest, in dBTP
    pub peak: Option<f32>,
}

/// Measures a strip. Somebody has to call [`Loudness::read`] every few seconds.
#[derive(Default)]
pub struct Loudness {
    read: u64,
    powers: VecDeque<f64>,
    /// The loudest momentary and the last short-term of each part, oldest first
    course: VecDeque<[f32; 2]>,
    /// How many steps the last one has
    parts: usize,
    on: bool,
    steps: u64,
    /// Since it was started or went on
    since: usize,
    momentary: Counts,
    short: Counts,
    peak: f32,
}

impl Loudness {
    /// How many parts [`Loudness::course`] goes back: five minutes
    pub const COURSE: usize = 300 * STEPS / Self::PART;
    /// The steps in each: half a second
    const PART: usize = 5;
    const MOMENTARY: usize = 4;
    const SHORT: usize = 3 * STEPS;

    /// What's there before it is of no interest.
    pub fn new(steps: &Steps) -> Self {
        Self { read: steps.written.load(Acquire), ..Self::default() }
    }

    /// Takes in what's new.
    pub fn read(&mut self, steps: &Steps) {
        let written = steps.written.load(Acquire);
        // those could be written over while they're read
        let oldest = written.saturating_sub(KEPT as u64 - 8);
        if self.read < oldest {
            self.read = oldest;
            self.pause();
        }
        for step in std::mem::replace(&mut self.read, written)..written {
            let both = steps.steps[step as usize % KEPT].load(Relaxed);
            self.add(f32::from_bits(both as u32) as f64, f32::from_bits((both >> 32) as u32));
        }
    }

    /// The sound was away, so nothing of before belongs to what comes.
    fn pause(&mut self) {
        self.powers.clear();
        self.since = 0;
    }
    /// It wasn't measured for a while.
    pub fn resume(&mut self, steps: &Steps) {
        self.read = steps.written.load(Acquire);
        self.pause();
        self.course.clear();
    }

    fn last(&self, steps: usize) -> Option<f64> {
        let enough = self.powers.len() >= steps;
        enough.then(|| self.powers.iter().rev().take(steps).sum::<f64>() / steps as f64)
    }

    fn add(&mut self, power: f64, peak: f32) {
        if self.powers.len() == Self::SHORT {
            self.powers.pop_front();
        }
        self.powers.push_back(power);
        let (momentary, short) = (self.last(Self::MOMENTARY), self.last(Self::SHORT));
        let [loud, slow] = [momentary, short].map(|p| p.map_or(f32::NEG_INFINITY, lufs));
        match self.course.back_mut().filter(|_| self.parts < Self::PART) {
            Some(last) => *last = [last[0].max(loud), slow],
            None => {
                if self.course.len() == Self::COURSE {
                    self.course.pop_front();
                }
                self.course.push_back([loud, slow]);
                self.parts = 0;
            }
        }
        self.parts += 1;
        if !self.on {
            return;
        }
        self.steps += 1;
        self.since += 1;
        self.peak = self.peak.max(peak);
        // only what's wholly of it
        momentary.filter(|_| self.since >= Self::MOMENTARY).into_iter().for_each(|p| self.momentary.add(p));
        short.filter(|_| self.since >= Self::SHORT).into_iter().for_each(|p| self.short.add(p));
    }

    /// Starts from nothing.
    pub fn start(&mut self) {
        (self.momentary, self.short) = Default::default();
        (self.on, self.steps, self.since, self.peak) = (true, 0, 0, 0.0);
    }
    /// Ends it, or goes on with what there is.
    pub fn set_on(&mut self, on: bool) {
        if on != self.on {
            (self.on, self.since) = (on, 0);
        }
    }
    pub fn is_on(&self) -> bool {
        self.on
    }

    pub fn measured(&self) -> Measured {
        let heard = |power: f64| Some(lufs(power)).filter(|l| *l > -100.0);
        let range = || {
            let near = self.short.near(20.0);
            let all: u64 = near.clone().map(|c| c.0).sum();
            let at = |part: f64| {
                let (place, mut before) = (((all - 1) as f64 * part).round() as u64, 0);
                near.clone().find_map(|(n, sum)| {
                    before += n;
                    (before > place).then(|| lufs(sum / *n as f64))
                })
            };
            if all == 0 { None } else { Some(at(0.95)? - at(0.1)?) }
        };
        Measured {
            on: self.on,
            seconds: self.steps as f32 / STEPS as f32,
            momentary: self.last(Self::MOMENTARY).and_then(heard),
            short: self.last(Self::SHORT).and_then(heard),
            integrated: mean(self.momentary.near(10.0)).map(lufs),
            range: range(),
            peak: Some(20.0 * self.peak.log10()).filter(|p| *p > -100.0),
        }
    }
    /// Momentary and short-term of the last minutes, for each half second, oldest first
    pub fn course(&self) -> impl ExactSizeIterator<Item = [f32; 2]> + '_ {
        self.course.iter().copied()
    }
}

pub(crate) fn all_weighing(rate: u32) -> Box<[Weighing]> {
    (0..STRIPS).map(|_| Weighing::new(rate)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Bench {
        steps: Steps,
        weighing: Weighing,
        loudness: Loudness,
        rate: u32,
        at: usize,
    }

    impl Bench {
        fn new(rate: u32) -> Self {
            let steps = Steps::default();
            let mut loudness = Loudness::new(&steps);
            loudness.start();
            Self { steps, weighing: Weighing::new(rate), loudness, rate, at: 0 }
        }
        /// A tone with a level in dB for each channel
        fn tone(&mut self, hz: f64, seconds: f64, levels: &[f64]) -> &mut Self {
            self.sound(seconds, levels.len() / 2, |t| {
                let wave = (t * hz * std::f64::consts::TAU).sin();
                levels.chunks(2).map(|l| [0, 1].map(|s| (10f64.powf(l[s] / 20.0) * wave) as f32)).collect()
            })
        }
        fn sound(&mut self, seconds: f64, pairs: usize, sound: impl Fn(f64) -> Vec<Frame>) -> &mut Self {
            let mut left = (seconds * self.rate as f64).round() as usize;
            while left > 0 {
                let frames = left.min(4096);
                let mut audio: Vec<Box<[Frame]>> = vec![vec![[0.0; 2]; frames].into(); pairs];
                for i in 0..frames {
                    let all = sound((self.at + i) as f64 / self.rate as f64);
                    audio.iter_mut().zip(all).for_each(|(pair, frame)| pair[i] = frame);
                }
                self.weighing.run(&self.steps, &audio, 0..frames, 1.0);
                self.loudness.read(&self.steps);
                self.at += frames;
                left -= frames;
            }
            self
        }
        fn now(&self) -> Measured {
            self.loudness.measured()
        }
    }
    fn near(value: Option<f32>, wanted: f32, by: f32) {
        assert!(value.is_some_and(|v| (v - wanted).abs() <= by), "{value:?} isn't {wanted}");
    }
    fn stereo(parts: &[(f64, f64)], rate: u32) -> Measured {
        let mut bench = Bench::new(rate);
        parts.iter().for_each(|(db, seconds)| {
            bench.tone(1000.0, *seconds, &[*db; 2]);
        });
        bench.now()
    }

    /// The signals of EBU Tech 3341 that can be made with its description
    #[test]
    fn as_loud_as_the_ebu_says() {
        for rate in [44_100, 48_000, 96_000] {
            for db in [-23.0, -33.0] {
                let now = stereo(&[(db, 20.0)], rate);
                [now.momentary, now.short, now.integrated].into_iter().for_each(|l| near(l, db as f32, 0.1));
                near(now.peak, db as f32, 0.1);
                assert_eq!(now.seconds, 20.0);
            }
        }
        let gated = stereo(&[(-36.0, 10.0), (-23.0, 60.0), (-36.0, 10.0)], 48_000);
        near(gated.integrated, -23.0, 0.1);
        let both = [(-72.0, 10.0), (-36.0, 10.0), (-23.0, 60.0), (-36.0, 10.0), (-72.0, 10.0)];
        near(stereo(&both, 48_000).integrated, -23.0, 0.1);
        near(stereo(&[(-26.0, 20.0), (-20.0, 20.1), (-26.0, 20.0)], 48_000).integrated, -23.0, 0.1);
        // left, right, centre, LFE and the surrounds: the LFE doesn't count
        let mut film = Bench::new(48_000);
        near(film.tone(1000.0, 20.0, &[-28.0, -28.0, -24.0, 0.0, -30.0, -30.0]).now().integrated, -23.0, 0.1);
    }

    #[test]
    fn short_and_momentary_follow() {
        let mut bench = Bench::new(48_000);
        for _ in 0..5 {
            bench.tone(1000.0, 1.34, &[-20.0; 2]).tone(1000.0, 1.66, &[-30.0; 2]);
        }
        near(bench.now().short, -23.0, 0.1);
        let mut bench = Bench::new(48_000);
        for _ in 0..10 {
            bench.tone(1000.0, 0.18, &[-20.0; 2]).tone(1000.0, 0.22, &[-30.0; 2]);
        }
        near(bench.now().momentary, -23.0, 0.1);
    }

    /// The signals of EBU Tech 3342
    #[test]
    fn the_range_is_as_the_ebu_says() {
        let twenty = |levels: &[f64]| levels.iter().map(|db| (*db, 20.0)).collect::<Vec<_>>();
        for (levels, range) in [
            (&[-20.0, -30.0][..], 10.0),
            (&[-20.0, -15.0], 5.0),
            (&[-40.0, -20.0], 20.0),
            (&[-50.0, -35.0, -20.0, -35.0, -50.0], 15.0),
        ] {
            near(stereo(&twenty(levels), 48_000).range, range, 1.0);
        }
    }

    /// As in EBU Tech 3341: between the samples it's louder than in them
    #[test]
    fn peaks_between_samples_are_found() {
        for (part, degrees) in [(4.0, 0.0), (4.0, 45.0), (6.0, 60.0), (8.0, 67.5)] {
            for rate in [44_100u32, 48_000, 96_000] {
                let mut bench = Bench::new(rate);
                let hz = rate as f64 / part;
                let wave = |t: f64| (t * hz * std::f64::consts::TAU + f64::to_radians(degrees)).sin() * 0.5;
                // without an edge at the start, which would be a peak of its own
                bench.sound(1.0, 1, |t| vec![[(wave(t) * (t * 10.0).min(1.0)) as f32; 2]]);
                let peak = bench.now().peak.unwrap();
                assert!((-6.42..=-5.82).contains(&peak), "{part} {degrees} {rate}: {peak}");
            }
        }
    }

    /// `cargo test --release -p busmix-engine loudness_speed -- --ignored --nocapture`
    #[test]
    #[ignore = "measures, on a quiet computer"]
    fn loudness_speed() {
        let (steps, mut weighing) = (Steps::default(), Weighing::new(48_000));
        let audio: Vec<Box<[Frame]>> = vec![(0..480).map(|i| [(i as f32 * 0.1).sin() * 0.3; 2]).collect()];
        let start = std::time::Instant::now();
        (0..1000).for_each(|_| weighing.run(&steps, &audio, 0..480, 1.0));
        println!("{:.3}% of a core for one stereo strip", start.elapsed().as_secs_f64() * 10.0);
    }

    #[test]
    fn it_stops_and_goes_on() {
        let mut bench = Bench::new(48_000);
        bench.tone(1000.0, 5.0, &[-23.0; 2]);
        bench.loudness.set_on(false);
        bench.tone(1000.0, 5.0, &[-3.0; 2]);
        let now = bench.now();
        near(now.integrated, -23.0, 0.1);
        near(now.momentary, -3.0, 0.1);
        assert!(!now.on && now.seconds == 5.0 && now.peak.unwrap() < -22.0);
        bench.tone(1000.0, 5.0, &[-23.0; 2]);
        bench.loudness.set_on(true);
        bench.tone(1000.0, 5.0, &[-23.0; 2]);
        near(bench.now().integrated, -23.0, 0.1);
        assert_eq!(bench.now().seconds, 10.0);
        bench.loudness.start();
        assert_eq!((bench.now().integrated, bench.now().seconds, bench.now().peak), (None, 0.0, None));
        // silence is none of these
        bench.weighing.silence(&bench.steps, 10 * 48_000);
        bench.loudness.read(&bench.steps);
        let now = bench.now();
        assert_eq!((now.seconds, now.integrated, now.momentary, now.range), (10.0, None, None, None));
        assert_eq!(bench.loudness.course().len(), 60);
    }
}

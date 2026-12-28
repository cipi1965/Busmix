//! What each input goes through before its fader: a gate, an equalizer and a compressor. They add no delay.
//!
//! Switching one on or off and changing its settings never clicks: everything glides to its new value.

use crate::{Frame, PAIRS};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

/// A number that a user interface sets, kept within its range.
pub struct Param {
    value: AtomicU32,
    normal: f32,
    range: RangeInclusive<f32>,
}

impl Param {
    const fn new(normal: f32, range: RangeInclusive<f32>) -> Self {
        Self { value: AtomicU32::new(normal.to_bits()), normal, range }
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.value.load(Relaxed))
    }
    pub fn set(&self, value: f32) {
        let value = if value.is_nan() { self.normal } else { value.clamp(*self.range.start(), *self.range.end()) };
        self.value.store(value.to_bits(), Relaxed);
    }
    pub fn range(&self) -> &RangeInclusive<f32> {
        &self.range
    }
    pub fn reset(&self) {
        self.set(self.normal);
    }
}

macro_rules! effect {
    ($(#[$doc:meta])* $name:ident { $($(#[$about:meta])* $param:ident: $normal:expr, $range:expr;)* }) => {
        $(#[$doc])*
        pub struct $name {
            pub on: AtomicBool,
            $($(#[$about])* pub $param: Param,)*
            /// The most it turned the sound down since the last look, in dB
            reduction: AtomicU32,
        }
        impl Default for $name {
            fn default() -> Self {
                Self {
                    on: AtomicBool::new(false),
                    $($param: Param::new($normal, $range),)*
                    reduction: AtomicU32::new(0),
                }
            }
        }
        impl $name {
            pub fn reset(&self) {
                self.on.store(false, Relaxed);
                $(self.$param.reset();)*
                self.reduction.store(0, Relaxed);
            }
            /// How much it turned the sound down at most since the last call, in dB
            pub fn take_reduction(&self) -> f32 {
                f32::from_bits(self.reduction.swap(0, Relaxed))
            }
            fn add_reduction(&self, db: f32) {
                // the bits of non-negative floats sort like the floats
                self.reduction.fetch_max(db.max(0.0).to_bits(), Relaxed);
            }
        }
    };
}

effect! {
    /// Turns the sound down while it's quieter than the threshold, such as a room's noise between words.
    Gate {
        /// In dB
        threshold: -45.0, -80.0..=0.0;
        /// How far down it turns the sound, in dB
        range: 40.0, 0.0..=80.0;
        /// How long it stays open after the sound got quiet, in ms
        hold: 150.0, 0.0..=2000.0;
        /// How long closing takes, in ms
        release: 150.0, 5.0..=2000.0;
    }
}

effect! {
    /// Turns the loud parts down, so that the rest can be louder.
    Compressor {
        /// In dB
        threshold: -20.0, -60.0..=0.0;
        /// How many dB more in give one dB more out, above the threshold
        ratio: 3.0, 1.0..=20.0;
        /// In ms
        attack: 10.0, 0.1..=200.0;
        /// In ms
        release: 150.0, 5.0..=2000.0;
        /// What's added afterwards, in dB
        makeup: 0.0, 0.0..=24.0;
    }
}

/// Bands with a frequency in Hz and a gain in dB, and a low cut.
pub struct Equalizer {
    pub on: AtomicBool,
    /// Whether what's below `cut` is taken away
    pub cutting: AtomicBool,
    pub cut: Param,
    /// Everything below this frequency
    pub low: Param,
    pub low_gain: Param,
    /// What's around this frequency
    pub mid: Param,
    pub mid_gain: Param,
    /// How narrow the middle band is
    pub mid_q: Param,
    /// Everything above this frequency
    pub high: Param,
    pub high_gain: Param,
}

impl Default for Equalizer {
    fn default() -> Self {
        let gain = || Param::new(0.0, -18.0..=18.0);
        Self {
            on: AtomicBool::new(false),
            cutting: AtomicBool::new(false),
            cut: Param::new(80.0, 20.0..=500.0),
            low: Param::new(150.0, 30.0..=1000.0),
            low_gain: gain(),
            mid: Param::new(2500.0, 100.0..=12_000.0),
            mid_gain: gain(),
            mid_q: Param::new(1.0, 0.3..=8.0),
            high: Param::new(8000.0, 1000.0..=16_000.0),
            high_gain: gain(),
        }
    }
}

impl Equalizer {
    pub fn reset(&self) {
        self.on.store(false, Relaxed);
        self.cutting.store(false, Relaxed);
        let bands = [&self.low, &self.low_gain, &self.mid, &self.mid_gain, &self.mid_q, &self.high, &self.high_gain];
        bands.into_iter().chain([&self.cut]).for_each(Param::reset);
    }

    /// How much louder it makes a frequency, in dB, whether it's on or not. For drawing its curve.
    pub fn response(&self, hz: f32, rate: f32) -> f32 {
        let warp = |hz: f32| (std::f64::consts::PI * hz.min(rate * 0.499) as f64 / rate as f64).tan();
        // of (a s² + b s + c) / (d s² + e s + f), where s is 1 at the band's frequency
        let curve = |middle: &Param, top: [f64; 3], bottom: [f64; 3]| {
            let w = warp(hz) / warp(middle.get().min(rate * 0.45));
            let size = |[a, b, c]: [f64; 3]| (c - a * w * w).hypot(b * w);
            20.0 * (size(top) / size(bottom)).log10()
        };
        let amount = |gain: &Param| 10f64.powf(gain.get() as f64 / 40.0);
        // Robert Bristow-Johnson's analog prototypes, all with a Q of 0.707 but the middle one
        let half = std::f64::consts::SQRT_2;
        let a = amount(&self.low_gain);
        let mut db = curve(&self.low, [a, a * a.sqrt() * half, a * a], [a, a.sqrt() * half, 1.0]);
        let (a, q) = (amount(&self.mid_gain), self.mid_q.get() as f64);
        db += curve(&self.mid, [1.0, a / q, 1.0], [1.0, 1.0 / (a * q), 1.0]);
        let a = amount(&self.high_gain);
        db += curve(&self.high, [a * a, a * a.sqrt() * half, a], [1.0, a.sqrt() * half, a]);
        if self.cutting.load(Relaxed) {
            db += curve(&self.cut, [1.0, 0.0, 0.0], [1.0, half, 1.0]);
        }
        db as f32
    }
}

/// The settings of an input's effects.
#[derive(Default)]
pub struct Effects {
    pub gate: Gate,
    pub equalizer: Equalizer,
    pub compressor: Compressor,
    /// The highest peak that came in
    peak: AtomicU32,
}

impl Effects {
    /// The highest peak that came in since the last call (1.0 is full scale), to set the gate by
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Relaxed))
    }
    pub(crate) fn add_peak(&self, peaks: Frame) {
        self.peak.fetch_max(peaks[0].max(peaks[1]).to_bits(), Relaxed);
    }
    pub fn reset(&self) {
        self.gate.reset();
        self.equalizer.reset();
        self.compressor.reset();
        self.take_peak();
    }
}

/// Settings move in steps this long.
const STEP: usize = 32;
/// How fast settings glide, and effects go when they're switched off
const GLIDE: f32 = 0.02;
/// Between opening and closing the gate, so that it doesn't flutter
const HYSTERESIS: f32 = 6.0;
const KNEE: f32 = 6.0;

fn gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}
fn decibels(gain: f32) -> f32 {
    20.0 * gain.max(1e-6).log10()
}
/// The highest of all channels
fn peak(audio: &[Box<[Frame]>], i: usize) -> f32 {
    audio.iter().fold(0.0, |peak, pair| peak.max(pair[i][0].abs()).max(pair[i][1].abs()))
}
fn turn(audio: &mut [Box<[Frame]>], i: usize, gain: f32) {
    audio.iter_mut().for_each(|pair| pair[i] = pair[i].map(|s| s * gain));
}
/// What a one-pole filter keeps with each step, for a time constant in seconds.
fn keep(seconds: f32, rate: f32) -> f32 {
    (-1.0 / (seconds * rate)).exp()
}

/// The state of an input's effects, on the audio thread.
pub(crate) struct Chain {
    gate: Gating,
    bands: [Band; 4],
    compressor: Compressing,
    /// Nothing is on or still going away
    resting: bool,
    /// Nothing was heard yet, so settings needn't glide
    fresh: bool,
}

impl Chain {
    pub fn new(rate: u32) -> Self {
        let rate = rate as f32;
        let band = |shape| Band::new(shape, rate);
        Self {
            gate: Gating { rate, gain: 1.0, envelope: 0.0, held: 0.0, open: true },
            bands: [band(Shape::Cut), band(Shape::Low), band(Shape::Peak), band(Shape::High)],
            compressor: Compressing { rate, held: 0.0, reduction: 0.0, makeup: 0.0 },
            resting: true,
            fresh: true,
        }
    }

    /// Forgets what was heard.
    pub fn reset(&mut self) {
        if !self.fresh {
            *self = Self::new(self.gate.rate as u32);
        }
    }

    /// The channels are turned down together, so that the sound stays in its place. `audio` has a buffer for each pair.
    pub fn run(&mut self, effects: &Effects, audio: &mut [Box<[Frame]>], frames: usize) {
        let Effects { gate, equalizer: eq, compressor, .. } = effects;
        let fresh = std::mem::take(&mut self.fresh);
        let on = [&gate.on, &eq.on, &compressor.on].map(|on| on.load(Relaxed));
        if self.resting && on == [false; 3] {
            return;
        }
        if fresh && on[0] {
            // starting open would let noise through
            (self.gate.open, self.gate.gain) = (false, gain(-gate.range.get()));
        }
        self.gate.run(gate, on[0], audio, frames);

        let cut = if on[1] && eq.cutting.load(Relaxed) { 1.0 } else { 0.0 };
        let level = |p: &Param| if on[1] { p.get() } else { 0.0 };
        let wanted = [
            [cut, eq.cut.get(), std::f32::consts::FRAC_1_SQRT_2],
            [level(&eq.low_gain), eq.low.get(), std::f32::consts::FRAC_1_SQRT_2],
            [level(&eq.mid_gain), eq.mid.get(), eq.mid_q.get()],
            [level(&eq.high_gain), eq.high.get(), std::f32::consts::FRAC_1_SQRT_2],
        ];
        for (band, wanted) in self.bands.iter_mut().zip(wanted) {
            band.run(wanted, fresh, audio, frames);
        }

        self.compressor.run(compressor, on[2], fresh, audio, frames);
        self.resting = self.gate.gain == 1.0
            && self.bands.iter().all(|b| b.now[0] == 0.0)
            && self.compressor.reduction == 0.0
            && self.compressor.makeup == 0.0;
    }
}

struct Gating {
    rate: f32,
    gain: f32,
    envelope: f32,
    /// Samples left before it may close
    held: f32,
    open: bool,
}

impl Gating {
    fn run(&mut self, gate: &Gate, on: bool, audio: &mut [Box<[Frame]>], frames: usize) {
        if !on && self.gain == 1.0 {
            (self.open, self.envelope) = (true, 0.0);
            return;
        }
        let opens = gain(gate.threshold.get());
        let closes = opens * gain(-HYSTERESIS);
        let hold = gate.hold.get() / 1000.0 * self.rate;
        let floor = gain(-gate.range.get());
        let opening = 1.0 - keep(0.001, self.rate);
        let closing = gain(-gate.range.get() / (gate.release.get() / 1000.0 * self.rate));
        // long enough to bridge the dips of a low voice
        let fall = keep(0.015, self.rate);
        let mut lowest = 1f32;
        for i in 0..frames {
            self.envelope = peak(audio, i).max(self.envelope * fall);
            if self.envelope >= opens || (self.open && self.envelope >= closes) {
                (self.open, self.held) = (true, hold);
            } else if self.held > 0.0 {
                self.held -= 1.0;
            } else {
                self.open = false;
            }
            if self.open || !on {
                self.gain += (1.0 - self.gain) * opening;
                if self.gain > 0.9999 {
                    self.gain = 1.0;
                }
            } else if self.gain > floor {
                self.gain = (self.gain * closing).max(floor);
            } else {
                self.gain += (floor - self.gain) * opening;
            }
            lowest = lowest.min(self.gain);
            turn(audio, i, self.gain);
        }
        // too small to matter, and slow to calculate with
        if self.envelope < 1e-15 {
            self.envelope = 0.0;
        }
        gate.add_reduction(-decibels(lowest));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Cut,
    Low,
    Peak,
    High,
}

/// A second-order filter in the trapezoidal state-variable form, which stays stable while its settings move.
/// (Andrew Simper, "Solving the continuous SVF equations using trapezoidal integration and equivalent currents")
struct Band {
    shape: Shape,
    rate: f32,
    /// Its gain in dB (or how much of the low cut there is, 0 to 1), frequency and Q
    now: [f32; 3],
    /// Of each pair
    state: [[[f32; 2]; 2]; PAIRS],
    /// a1, a2, a3, then how much of the input, band and low go into the output
    factors: [f32; 6],
}

impl Band {
    fn new(shape: Shape, rate: f32) -> Self {
        Self { shape, rate, now: [0.0, 1000.0, 1.0], state: Default::default(), factors: [0.0; 6] }
    }

    fn tune(&mut self) {
        let [level, hz, q] = self.now;
        let g = (std::f32::consts::PI * hz.min(self.rate * 0.45) / self.rate).tan();
        let a = 10f32.powf(level / 40.0);
        let (g, k, out) = match self.shape {
            // `level` is how much is taken away
            Shape::Cut => (g, 1.0 / q, [1.0, -level / q, -level]),
            Shape::Low => (g / a.sqrt(), 1.0 / q, [1.0, (a - 1.0) / q, a * a - 1.0]),
            Shape::Peak => (g, 1.0 / (q * a), [1.0, (a * a - 1.0) / (q * a), 0.0]),
            Shape::High => (g * a.sqrt(), 1.0 / q, [a * a, (1.0 - a) * a / q, 1.0 - a * a]),
        };
        let a1 = 1.0 / (1.0 + g * (g + k));
        self.factors = [a1, g * a1, g * g * a1, out[0], out[1], out[2]];
    }

    fn run(&mut self, wanted: [f32; 3], jump: bool, audio: &mut [Box<[Frame]>], frames: usize) {
        if self.now[0] == 0.0 {
            // it does nothing, so its frequency can jump
            (self.now[1], self.now[2]) = (wanted[1], wanted[2]);
            if wanted[0] == 0.0 {
                self.state = Default::default();
                return;
            }
            self.tune();
        }
        if jump {
            self.now = wanted;
            self.tune();
        }
        let glide = 1.0 - keep(GLIDE, self.rate / STEP as f32);
        for start in (0..frames).step_by(STEP) {
            let step = start..(start + STEP).min(frames);
            let first = self.factors;
            let mut slope = [0.0; 6];
            if self.now != wanted {
                self.now[0] += (wanted[0] - self.now[0]) * glide;
                // evenly over octaves
                self.now[1] *= (wanted[1] / self.now[1]).powf(glide);
                self.now[2] += (wanted[2] - self.now[2]) * glide;
                let near = |i: usize, by: f32| (self.now[i] - wanted[i]).abs() < by;
                if near(0, 1e-3) && near(1, wanted[1] * 1e-3) && near(2, 1e-3) {
                    self.now = wanted;
                }
                self.tune();
                // in a straight line, as steps can be heard
                slope = std::array::from_fn(|i| (self.factors[i] - first[i]) / step.len() as f32);
            }
            for (pair, state) in audio.iter_mut().zip(&mut self.state) {
                let mut factors = first;
                for frame in &mut pair[step.clone()] {
                    factors = std::array::from_fn(|i| factors[i] + slope[i]);
                    let [a1, a2, a3, input, band, low] = factors;
                    for (sample, [s1, s2]) in frame.iter_mut().zip(state.iter_mut()) {
                        // far beyond full scale; without a limit, nonsense from a device could stay in here for good
                        let x = sample.clamp(-1e3, 1e3);
                        let v3 = x - *s2;
                        let v1 = a1 * *s1 + a2 * v3;
                        let v2 = *s2 + a2 * *s1 + a3 * v3;
                        *s1 = 2.0 * v1 - *s1;
                        *s2 = 2.0 * v2 - *s2;
                        *sample = input * x + band * v1 + low * v2;
                    }
                }
            }
        }
        for s in self.state.as_flattened_mut().as_flattened_mut().iter_mut().filter(|s| s.abs() < 1e-15) {
            // too small to matter, and slow to calculate with
            *s = 0.0;
        }
    }
}

/// With a soft knee, and smoothed in dB so that attack and release sound even.
/// (Giannoulis, Massberg and Reiss, "Digital dynamic range compressor design", the smooth decoupled detector)
struct Compressing {
    rate: f32,
    /// The reduction in dB, after the release and after the attack
    held: f32,
    reduction: f32,
    makeup: f32,
}

impl Compressing {
    fn run(&mut self, settings: &Compressor, on: bool, jump: bool, audio: &mut [Box<[Frame]>], frames: usize) {
        if !on && self.reduction == 0.0 && self.makeup == 0.0 {
            self.held = 0.0;
            return;
        }
        let threshold = settings.threshold.get();
        let slope = 1.0 - 1.0 / settings.ratio.get();
        let (attack, release, makeup) = match on {
            true => (settings.attack.get() / 1000.0, settings.release.get() / 1000.0, settings.makeup.get()),
            false => (GLIDE, GLIDE, 0.0),
        };
        let (attack, release, glide) = (keep(attack, self.rate), keep(release, self.rate), keep(GLIDE, self.rate));
        if jump {
            self.makeup = makeup;
        }
        let mut most = 0f32;
        for i in 0..frames {
            let over = decibels(peak(audio, i)) - threshold;
            let wanted = match over {
                _ if !on || over <= -KNEE / 2.0 => 0.0,
                _ if over < KNEE / 2.0 => slope * (over + KNEE / 2.0).powi(2) / (2.0 * KNEE),
                _ => slope * over,
            };
            self.held = wanted.max(wanted + (self.held - wanted) * release);
            self.reduction = self.held + (self.reduction - self.held) * attack;
            self.makeup = makeup + (self.makeup - makeup) * glide;
            most = most.max(self.reduction);
            let gain = gain(self.makeup - self.reduction);
            turn(audio, i, gain);
        }
        if !on && self.reduction < 1e-3 && self.makeup < 1e-3 {
            (self.held, self.reduction, self.makeup) = (0.0, 0.0, 0.0);
        }
        settings.add_reduction(most);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    fn tone(hz: f32, level: f32, seconds: f32) -> Vec<Frame> {
        let sample = |i: usize| level * ((hz / RATE) as f64 * i as f64 * std::f64::consts::TAU).sin() as f32;
        (0..(seconds * RATE) as usize).map(|i| [sample(i), -0.5 * sample(i)]).collect()
    }
    fn run(chain: &mut Chain, effects: &Effects, audio: &mut [Frame]) {
        for block in audio.chunks_mut(480) {
            let mut pairs = [Box::from(&*block)];
            chain.run(effects, &mut pairs, block.len());
            block.copy_from_slice(&pairs[0]);
        }
    }
    fn through(effects: &Effects, mut audio: Vec<Frame>) -> Vec<Frame> {
        run(&mut Chain::new(RATE as u32), effects, &mut audio);
        audio
    }
    /// The level of the last quarter, as a sine's peak in dB
    fn level(audio: &[Frame]) -> f32 {
        let end = &audio[audio.len() * 3 / 4..];
        let power = end.iter().map(|f| (f[0] * f[0]) as f64).sum::<f64>() / end.len() as f64;
        10.0 * (2.0 * power).log10() as f32
    }

    #[test]
    fn without_effects_nothing_changes() {
        let audio = tone(440.0, 0.7, 0.1);
        assert_eq!(through(&Effects::default(), audio.clone()), audio);
        // an equalizer with all bands at 0 dB, and a compressor that has nothing to do
        let effects = Effects::default();
        effects.equalizer.on.store(true, Relaxed);
        effects.compressor.on.store(true, Relaxed);
        effects.compressor.threshold.set(0.0);
        let quiet = tone(440.0, 0.3, 0.1);
        assert_eq!(through(&effects, quiet.clone()), quiet);
    }

    #[test]
    fn settings_stay_in_range() {
        let gate = Gate::default();
        gate.threshold.set(12.0);
        assert_eq!(gate.threshold.get(), 0.0);
        gate.threshold.set(f32::NAN);
        assert_eq!(gate.threshold.get(), -45.0);
        gate.threshold.set(f32::NEG_INFINITY);
        assert_eq!(gate.threshold.get(), -80.0);
    }

    #[test]
    fn the_equalizer_follows_the_textbook() {
        type Set = fn(&Equalizer, f32);
        let bands: [(&str, Set); 5] = [
            ("low", |e, db| e.low_gain.set(db)),
            ("high", |e, db| e.high_gain.set(db)),
            ("mid", |e, db| {
                e.mid_gain.set(db);
                e.mid_q.set(2.0);
            }),
            ("cut", |e, _| e.cutting.store(true, Relaxed)),
            ("all", |e, db| {
                e.cutting.store(true, Relaxed);
                e.low_gain.set(db);
                e.mid_gain.set(-db / 2.0);
                e.high_gain.set(db / 2.0);
            }),
        ];
        for (what, set) in bands {
            for db in [-18.0f32, -6.0, 3.0, 12.0] {
                for hz in [40.0, 150.0, 400.0, 1000.0, 2500.0, 3000.0, 8000.0, 15_000.0] {
                    let effects = Effects::default();
                    effects.equalizer.on.store(true, Relaxed);
                    set(&effects.equalizer, db);
                    let expected = effects.equalizer.response(hz, RATE);
                    let got = level(&through(&effects, tone(hz, 0.1, 0.4))) + 20.0;
                    assert!((got - expected).abs() < 0.1, "{what} {db} dB at {hz} Hz: {got} instead of {expected}");
                }
            }
        }
    }

    #[test]
    fn the_curve_is_right_where_its_known() {
        let near = |a: f32, b: f32| assert!((a - b).abs() < 0.05, "{a} instead of {b}");
        let e = Equalizer::default();
        near(e.response(1000.0, RATE), 0.0);
        e.low_gain.set(6.0);
        near(e.response(20.0, RATE), 6.0);
        near(e.response(150.0, RATE), 3.0);
        e.low_gain.set(0.0);
        e.high_gain.set(-8.0);
        near(e.response(8000.0, RATE), -4.0);
        near(e.response(23_000.0, RATE), -8.0);
        e.high_gain.set(0.0);
        e.mid_gain.set(9.0);
        near(e.response(2500.0, RATE), 9.0);
        e.mid_gain.set(0.0);
        e.cutting.store(true, Relaxed);
        near(e.response(80.0, RATE), -3.01);
        near(e.response(40.0, RATE), -12.3);
    }

    #[test]
    fn the_compressor_keeps_to_its_ratio() {
        for (input, expected) in [(-40.0, -40.0), (-30.0, -30.0), (-20.0, -20.5625), (-10.0, -17.5), (0.0, -15.0)] {
            let effects = Effects::default();
            let c = &effects.compressor;
            c.on.store(true, Relaxed);
            c.ratio.set(4.0);
            let got = level(&through(&effects, tone(1000.0, gain(input), 1.0)));
            assert!((got - expected).abs() < 0.35, "{input} dB became {got} instead of {expected}");
            assert!((c.take_reduction() - (input - expected)).abs() < 0.35);
            c.makeup.set(6.0);
            let louder = level(&through(&effects, tone(1000.0, gain(input), 1.0)));
            assert!((louder - got - 6.0).abs() < 0.01);
        }
    }

    #[test]
    fn the_compressor_takes_its_time() {
        let effects = Effects::default();
        let c = &effects.compressor;
        c.on.store(true, Relaxed);
        c.attack.set(20.0);
        c.release.set(200.0);
        // a constant level shows the gain directly: 0 dB in, 13.3 dB less in the end
        let mut audio = vec![[1.0; 2]; 24_000];
        audio.extend(vec![[0.01; 2]; 48_000]);
        let audio = through(&effects, audio);
        let reduction = |i: usize, input: f32| -20.0 * (audio[i][0] / input).log10();
        let end = reduction(23_999, 1.0);
        assert!((end - 13.333).abs() < 0.05, "{end}");
        // after one time constant, 63% of the way
        let attack = reduction(960, 1.0) / end;
        assert!((attack - 0.632).abs() < 0.02, "{attack}");
        let release = reduction(24_000 + 9600, 0.01) / end;
        assert!((0.36..0.46).contains(&release), "{release}");
    }

    #[test]
    fn the_gate_closes_between_words() {
        let effects = Effects::default();
        let g = &effects.gate;
        g.on.store(true, Relaxed);
        let (noise, voice) = (gain(-60.0), gain(-20.0));
        let audio = [tone(200.0, noise, 0.5), tone(200.0, voice, 0.5), tone(200.0, noise, 1.0)].concat();
        let out = through(&effects, audio.clone());
        let level_at = |from: usize| level(&out[from - 9600..from]);
        assert!((level_at(24_000) + 100.0).abs() < 0.5, "noise at first: {}", level_at(24_000));
        assert!((level_at(48_000) + 20.0).abs() < 0.01, "voice: {}", level_at(48_000));
        // still open while it holds
        let held = 48_000 + 4800;
        assert_eq!(out[held], audio[held]);
        assert!((level_at(96_000) + 100.0).abs() < 0.5, "noise after: {}", level_at(96_000));
        assert!((g.take_reduction() - 40.0).abs() < 0.1);
        // opens within a few ms
        assert!((out[24_000 + 300][0] / audio[24_000 + 300][0] - 1.0).abs() < 0.01);
    }

    #[test]
    fn the_gate_doesnt_flutter() {
        let effects = Effects::default();
        effects.gate.on.store(true, Relaxed);
        effects.gate.hold.set(0.0);
        // a low voice whose level goes up and down around the threshold
        let mut audio = tone(80.0, 1.0, 2.0);
        for (i, f) in audio.iter_mut().enumerate() {
            let db = -43.0 + 3.0 * (i as f32 / RATE * 5.0 * std::f32::consts::TAU).sin();
            *f = f.map(|s| s * gain(db));
        }
        let out = through(&effects, audio.clone());
        assert_eq!(out[24_000..], audio[24_000..]);
    }

    /// How bent the wave is at most: clicks and steps show up here.
    fn roughest(audio: &[Frame]) -> f32 {
        audio.windows(3).map(|w| (w[2][0] - 2.0 * w[1][0] + w[0][0]).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn nothing_clicks() {
        type Change = fn(&Effects, bool);
        let changes: [(&str, Change); 8] = [
            ("gate", |e, on| e.gate.on.store(on, Relaxed)),
            ("equalizer", |e, on| e.equalizer.on.store(on, Relaxed)),
            ("cut", |e, on| e.equalizer.cutting.store(on, Relaxed)),
            ("low", |e, on| e.equalizer.low_gain.set(if on { 12.0 } else { -12.0 })),
            ("frequency", |e, on| e.equalizer.mid.set(if on { 100.0 } else { 12_000.0 })),
            ("q", |e, on| e.equalizer.mid_q.set(if on { 0.3 } else { 8.0 })),
            ("compressor", |e, on| e.compressor.on.store(on, Relaxed)),
            ("makeup", |e, on| e.compressor.makeup.set(if on { 12.0 } else { 0.0 })),
        ];
        let input = tone(100.0, 0.05, 0.1);
        for (what, change) in changes {
            let effects = Effects::default();
            [&effects.equalizer.on, &effects.compressor.on].iter().for_each(|on| on.store(true, Relaxed));
            effects.equalizer.cutting.store(true, Relaxed);
            effects.equalizer.low_gain.set(12.0);
            effects.equalizer.mid_gain.set(12.0);
            // closes on this tone, fully
            effects.gate.threshold.set(0.0);
            let mut chain = Chain::new(RATE as u32);
            let mut all = vec![];
            for i in 0..20 {
                change(&effects, i % 2 == 0);
                let mut audio = input.clone();
                run(&mut chain, &effects, &mut audio);
                all.extend(audio);
            }
            // a tone of the loudest level there is bends this much; a click of 1% of it would be more
            let loudest = all.as_flattened().iter().fold(0.0, |p: f32, x| p.max(x.abs()));
            let smooth = loudest * (100.0 / RATE * std::f32::consts::TAU).powi(2);
            let rough = roughest(&all[480..]);
            assert!(rough < smooth + 0.01 * loudest, "{what}: {rough}, a smooth tone has {smooth}, peak {loudest}");
        }
    }

    #[test]
    fn nonsense_passes_by() {
        let effects = Effects::default();
        [&effects.gate.on, &effects.equalizer.on, &effects.compressor.on].iter().for_each(|on| on.store(true, Relaxed));
        effects.equalizer.cutting.store(true, Relaxed);
        effects.equalizer.low_gain.set(18.0);
        effects.equalizer.high_gain.set(18.0);
        let mut chain = Chain::new(RATE as u32);
        for bad in [f32::MAX, -f32::MAX, f32::MIN_POSITIVE, 1e-42, 1e20] {
            let mut audio = vec![[bad, -bad]; 480];
            run(&mut chain, &effects, &mut audio);
            assert!(audio.iter().flatten().all(|s| s.is_finite()), "{bad}");
        }
        let settle = tone(1000.0, 0.1, 5.0);
        let mut after = settle.clone();
        run(&mut chain, &effects, &mut after);
        assert!((level(&after) - level(&through(&effects, settle))).abs() < 0.01);
        // and it comes to rest: nothing tiny keeps going round
        run(&mut chain, &effects, &mut vec![[0.0; 2]; 480_000]);
        assert!(chain.bands.iter().all(|b| b.state == [[[0.0; 2]; 2]; PAIRS]));
    }

    #[test]
    fn switched_off_it_rests() {
        let effects = Effects::default();
        let on = [&effects.gate.on, &effects.equalizer.on, &effects.compressor.on];
        on.iter().for_each(|on| on.store(true, Relaxed));
        effects.equalizer.mid_gain.set(6.0);
        effects.compressor.makeup.set(6.0);
        let mut chain = Chain::new(RATE as u32);
        run(&mut chain, &effects, &mut tone(300.0, 0.5, 0.5));
        assert!(!chain.resting);
        on.iter().for_each(|on| on.store(false, Relaxed));
        run(&mut chain, &effects, &mut tone(300.0, 0.5, 0.5));
        assert!(chain.resting);
    }

    /// `cargo test --release -p busmix-engine speed -- --ignored --nocapture`
    #[test]
    #[ignore = "measures, on a quiet computer"]
    fn speed() {
        let effects = Effects::default();
        let all = [&effects.gate.on, &effects.equalizer.on, &effects.equalizer.cutting, &effects.compressor.on];
        all.iter().for_each(|on| on.store(true, Relaxed));
        [&effects.equalizer.low_gain, &effects.equalizer.mid_gain, &effects.equalizer.high_gain]
            .iter()
            .for_each(|g| g.set(3.0));
        let mut chain = Chain::new(RATE as u32);
        for (what, level) in [("speech", 0.3), ("silence", 0.0)] {
            let mut audio = tone(300.0, level, 10.0);
            let start = std::time::Instant::now();
            run(&mut chain, &effects, &mut audio);
            println!("{what}: {:.3}% of a core for one input", start.elapsed().as_secs_f64() * 10.0);
        }
    }
}

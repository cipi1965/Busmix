//! What each input goes through before its fader: noise removal, a gate, an equalizer and a compressor. A bus has all
//! but the gate, and a limiter after its fader. Only noise removal adds a delay. Both can go down while others are
//! heard, too.
//!
//! Switching one on or off and changing its settings never clicks: everything glides to its new value.

use crate::denoise::{self, Denoising};
use crate::engine::peaks;
use crate::{Frame, PAIRS};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

/// A number that a user interface sets, kept within its range.
pub struct Param {
    value: AtomicU32,
    normal: f32,
    range: RangeInclusive<f32>,
}

impl Param {
    pub(crate) const fn new(normal: f32, range: RangeInclusive<f32>) -> Self {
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
            pub(crate) fn add_reduction(&self, db: f32) {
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

effect! {
    /// Never lets a peak through that's above the ceiling.
    Limiter {
        /// In dB
        ceiling: -1.0, -24.0..=0.0;
        /// In ms
        release: 100.0, 5.0..=2000.0;
    }
}

/// Takes the noise away from a voice, which makes it late: see [`NoiseRemoval::delay`].
pub struct NoiseRemoval {
    pub on: AtomicBool,
    /// How far down it turns the noise, in dB. It may not find all of it.
    pub amount: Param,
}

impl Default for NoiseRemoval {
    fn default() -> Self {
        Self { on: AtomicBool::new(false), amount: Param::new(40.0, 0.0..=60.0) }
    }
}

impl NoiseRemoval {
    pub fn reset(&self) {
        self.on.store(false, Relaxed);
        self.amount.reset();
    }
    /// How much later the sound is with it, in ms
    pub fn delay(rate: u32) -> f32 {
        denoise::delay(rate) as f32 / rate as f32 * 1000.0
    }
}

/// Turns the strip down while one of the inputs it listens to is louder than the threshold.
pub struct Ducking {
    pub on: AtomicBool,
    /// The inputs, a bit each. It hears them before their faders, but not if they're silent there.
    pub listens: AtomicU64,
    /// Whether an input goes down in all buses. A bus always goes down as a whole.
    pub everywhere: AtomicBool,
    /// If not, the buses it goes down in, a bit each
    pub only: AtomicU64,
    /// In dB
    pub threshold: Param,
    /// How far down it turns the strip, in dB
    pub range: Param,
    /// How long that takes, in ms
    pub attack: Param,
    /// How long it stays down after the others got quiet, in ms
    pub hold: Param,
    /// How long coming back takes, in ms
    pub release: Param,
    reduction: AtomicU32,
    /// The highest peak of the others since the last look
    level: AtomicU32,
}

impl Default for Ducking {
    fn default() -> Self {
        Self {
            on: AtomicBool::new(false),
            listens: AtomicU64::new(0),
            everywhere: AtomicBool::new(true),
            only: AtomicU64::new(0),
            threshold: Param::new(-40.0, -80.0..=0.0),
            range: Param::new(12.0, 0.0..=40.0),
            attack: Param::new(50.0, 5.0..=2000.0),
            hold: Param::new(500.0, 0.0..=5000.0),
            release: Param::new(800.0, 5.0..=5000.0),
            reduction: AtomicU32::new(0),
            level: AtomicU32::new(0),
        }
    }
}

impl Ducking {
    pub fn reset(&self) {
        self.on.store(false, Relaxed);
        self.everywhere.store(true, Relaxed);
        [&self.listens, &self.only].iter().for_each(|set| set.store(0, Relaxed));
        [&self.threshold, &self.range, &self.attack, &self.hold, &self.release].iter().for_each(|p| p.reset());
        [&self.reduction, &self.level].iter().for_each(|most| most.store(0, Relaxed));
    }
    /// How much it turned the strip down at most since the last call, in dB
    pub fn take_reduction(&self) -> f32 {
        f32::from_bits(self.reduction.swap(0, Relaxed))
    }
    /// The highest peak of the inputs it listens to since the last call (1.0 is full scale), to set the threshold by
    pub fn take_level(&self) -> f32 {
        f32::from_bits(self.level.swap(0, Relaxed))
    }
    /// Whether an input goes down in a bus
    pub fn acts_on(&self, bus: usize) -> bool {
        self.everywhere.load(Relaxed) || self.only.load(Relaxed) & 1 << bus != 0
    }
    pub(crate) fn add_reduction(&self, db: f32) {
        self.reduction.fetch_max(db.max(0.0).to_bits(), Relaxed);
    }
    pub(crate) fn add_level(&self, peak: f32) {
        self.level.fetch_max(peak.to_bits(), Relaxed);
    }
}

/// Bands with a frequency in Hz and a gain in dB, and a cut at each end.
pub struct Equalizer {
    pub on: AtomicBool,
    /// Whether what's below `cut` is taken away
    pub cutting: AtomicBool,
    /// By 24 dB per octave instead of 12
    pub cut_steep: AtomicBool,
    pub cut: Param,
    /// Everything below this frequency, or with `low_bell` what's around it
    pub low: Param,
    pub low_on: AtomicBool,
    pub low_bell: AtomicBool,
    pub low_gain: Param,
    /// How narrow it is; of a shelf, how steep, up to `STEEPEST_SHELF`
    pub low_q: Param,
    /// What's around this frequency
    pub low_mid: Param,
    pub low_mid_on: AtomicBool,
    pub low_mid_gain: Param,
    pub low_mid_q: Param,
    /// What's around this frequency, usually higher
    pub mid: Param,
    pub mid_on: AtomicBool,
    pub mid_gain: Param,
    pub mid_q: Param,
    /// Everything above this frequency, or with `high_bell` what's around it
    pub high: Param,
    pub high_on: AtomicBool,
    pub high_bell: AtomicBool,
    pub high_gain: Param,
    pub high_q: Param,
    /// Whether what's above `high_cut` is taken away
    pub high_cutting: AtomicBool,
    pub high_cut_steep: AtomicBool,
    pub high_cut: Param,
}

impl Default for Equalizer {
    fn default() -> Self {
        let gain = || Param::new(0.0, -18.0..=18.0);
        let shelf = || Param::new(FLAT, 0.3..=16.0);
        let bell = || Param::new(1.0, 0.3..=16.0);
        let (on, off) = (|| AtomicBool::new(true), || AtomicBool::new(false));
        Self {
            on: off(),
            cutting: off(),
            cut_steep: off(),
            cut: Param::new(80.0, 20.0..=500.0),
            low: Param::new(150.0, 30.0..=1000.0),
            low_on: on(),
            low_bell: off(),
            low_gain: gain(),
            low_q: shelf(),
            low_mid: Param::new(400.0, 50.0..=5000.0),
            low_mid_on: on(),
            low_mid_gain: gain(),
            low_mid_q: bell(),
            mid: Param::new(2500.0, 100.0..=12_000.0),
            mid_on: on(),
            mid_gain: gain(),
            mid_q: bell(),
            high: Param::new(8000.0, 1000.0..=16_000.0),
            high_on: on(),
            high_bell: off(),
            high_gain: gain(),
            high_q: shelf(),
            high_cutting: off(),
            high_cut_steep: off(),
            high_cut: Param::new(16_000.0, 1000.0..=20_000.0),
        }
    }
}

impl Equalizer {
    pub fn reset(&self) {
        for off in [
            &self.on,
            &self.cutting,
            &self.cut_steep,
            &self.low_bell,
            &self.high_bell,
            &self.high_cutting,
            &self.high_cut_steep,
        ] {
            off.store(false, Relaxed);
        }
        for on in [&self.low_on, &self.low_mid_on, &self.mid_on, &self.high_on] {
            on.store(true, Relaxed);
        }
        for param in [
            &self.cut,
            &self.low,
            &self.low_gain,
            &self.low_q,
            &self.low_mid,
            &self.low_mid_gain,
            &self.low_mid_q,
            &self.mid,
            &self.mid_gain,
            &self.mid_q,
            &self.high,
            &self.high_gain,
            &self.high_q,
            &self.high_cut,
        ] {
            param.reset();
        }
    }

    /// The filters it's made of, in the order the sound goes through them: the shape, then the gain in dB (or 1 for a
    /// cut that's on), the frequency and Q. One with a 0 does nothing.
    fn stages(&self) -> [(Shape, [f32; 3]); STAGES] {
        let on = |switch: &AtomicBool| switch.load(Relaxed);
        let band = |switch: &AtomicBool, gain: &Param, hz: &Param, q: &Param| {
            [if on(switch) { gain.get() } else { 0.0 }, hz.get(), q.get()]
        };
        let either = |bell: &AtomicBool, shelf, [gain, hz, q]: [f32; 3]| {
            if on(bell) { (Shape::Peak, [gain, hz, q]) } else { (shelf, [gain, hz, q.min(STEEPEST_SHELF)]) }
        };
        let cut = |shape, switch: &AtomicBool, steep: &AtomicBool, hz: &Param| {
            let amount = |on: bool| if on { 1.0 } else { 0.0 };
            // both together are as flat as the single one
            let first = if on(steep) { STEEP[0] } else { FLAT };
            [
                (shape, [amount(on(switch)), hz.get(), first]),
                (shape, [amount(on(switch) && on(steep)), hz.get(), STEEP[1]]),
            ]
        };
        let [cut1, cut2] = cut(Shape::Cut, &self.cutting, &self.cut_steep, &self.cut);
        let [top1, top2] = cut(Shape::Top, &self.high_cutting, &self.high_cut_steep, &self.high_cut);
        [
            cut1,
            cut2,
            either(&self.low_bell, Shape::Low, band(&self.low_on, &self.low_gain, &self.low, &self.low_q)),
            (Shape::Peak, band(&self.low_mid_on, &self.low_mid_gain, &self.low_mid, &self.low_mid_q)),
            (Shape::Peak, band(&self.mid_on, &self.mid_gain, &self.mid, &self.mid_q)),
            either(&self.high_bell, Shape::High, band(&self.high_on, &self.high_gain, &self.high, &self.high_q)),
            top1,
            top2,
        ]
    }

    /// How much louder it makes a frequency, in dB, whether it's on or not. For drawing its curve.
    pub fn response(&self, hz: f32, rate: f32) -> f32 {
        self.responses(hz, rate).iter().sum()
    }
    /// The same for each of its bands: the low cut, low, low mid, mid, high and the high cut
    pub fn responses(&self, hz: f32, rate: f32) -> [f32; 6] {
        let warp = |hz: f32| (std::f64::consts::PI * hz.min(rate * 0.499) as f64 / rate as f64).tan();
        let stage = |(shape, [level, middle, q]): (Shape, [f32; 3])| {
            if level == 0.0 {
                return 0.0;
            }
            let (a, q) = (10f64.powf(level as f64 / 40.0), q as f64);
            // (a s² + b s + c) / (d s² + e s + f), where s is 1 at the band's frequency: Robert Bristow-Johnson's analog
            // prototypes
            let (top, bottom) = match shape {
                Shape::Cut => ([1.0, 0.0, 0.0], [1.0, 1.0 / q, 1.0]),
                Shape::Low => ([a, a * a.sqrt() / q, a * a], [a, a.sqrt() / q, 1.0]),
                Shape::Peak => ([1.0, a / q, 1.0], [1.0, 1.0 / (a * q), 1.0]),
                Shape::High => ([a * a, a * a.sqrt() / q, a], [1.0, a.sqrt() / q, a]),
                Shape::Top => ([0.0, 0.0, 1.0], [1.0, 1.0 / q, 1.0]),
            };
            let w = warp(hz) / warp(middle.min(rate * 0.45));
            let size = |[a, b, c]: [f64; 3]| (c - a * w * w).hypot(b * w);
            20.0 * (size(top) / size(bottom)).log10()
        };
        let [cut1, cut2, low, low_mid, mid, high, top1, top2] = self.stages().map(stage);
        [cut1 + cut2, low, low_mid, mid, high, top1 + top2].map(|db| db as f32)
    }
}

/// The settings of the effects of an input or a bus.
#[derive(Default)]
pub struct Effects {
    /// Only inputs use it
    pub noise: NoiseRemoval,
    /// Only inputs use it
    pub gate: Gate,
    pub equalizer: Equalizer,
    pub compressor: Compressor,
    pub ducking: Ducking,
    /// Only buses use it
    pub limiter: Limiter,
    /// The highest peak that came to the gate
    peak: AtomicU32,
}

impl Effects {
    /// The highest peak that came to the gate since the last call (1.0 is full scale), to set it by
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Relaxed))
    }
    fn add_peak(&self, peaks: Frame) {
        self.peak.fetch_max(peaks[0].max(peaks[1]).to_bits(), Relaxed);
    }
    pub fn reset(&self) {
        self.noise.reset();
        self.gate.reset();
        self.equalizer.reset();
        self.compressor.reset();
        self.ducking.reset();
        self.limiter.reset();
        self.take_peak();
    }
}

/// The filters of an equalizer: one for each band, and two for each cut
const STAGES: usize = 8;
/// The highest Q of a shelf. It has a bump beside its frequency that grows with Q, far above the shelf's own gain.
pub const STEEPEST_SHELF: f32 = 4.0;
/// The Q of a filter that's as steep as it can be without a bump
const FLAT: f32 = std::f32::consts::FRAC_1_SQRT_2;
/// Those of two filters that are so together (Butterworth, fourth order)
const STEEP: [f32; 2] = [0.541_196_1, 1.306_563];
/// Settings move in steps this long.
const STEP: usize = 32;
/// How fast settings glide, and effects go when they're switched off
pub(crate) const GLIDE: f32 = 0.02;
/// Between opening and closing the gate, so that it doesn't flutter
const HYSTERESIS: f32 = 6.0;
const KNEE: f32 = 6.0;

pub(crate) fn gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}
pub(crate) fn decibels(gain: f32) -> f32 {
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
pub(crate) fn keep(seconds: f32, rate: f32) -> f32 {
    (-1.0 / (seconds * rate)).exp()
}

/// The state of the effects before a fader, on the audio thread.
pub(crate) struct Chain {
    noise: Denoising,
    gate: Gating,
    bands: [Band; STAGES],
    compressor: Compressing,
    /// Nothing is on or still going away
    resting: bool,
    /// Nothing was heard yet, so settings needn't glide
    fresh: bool,
}

impl Chain {
    /// `place` is another number for each strip: see [`Denoising::new`].
    pub fn new(rate: u32, place: usize) -> Self {
        let (gate, bands, compressor) = Self::usual(rate as f32);
        Self { noise: Denoising::new(rate, place), gate, bands, compressor, resting: true, fresh: true }
    }

    fn usual(rate: f32) -> (Gating, [Band; STAGES], Compressing) {
        (
            Gating { rate, gain: 1.0, envelope: 0.0, held: 0.0, open: true },
            std::array::from_fn(|_| Band::new(rate)),
            Compressing { rate, held: 0.0, reduction: 0.0, makeup: 0.0 },
        )
    }

    /// Makes this thread ready for noise removal.
    pub fn prepare(&mut self) {
        self.noise.prepare();
    }

    /// While nothing comes in. The gate is closed then, as it will be when something does.
    pub fn rest(&mut self, effects: &Effects) {
        self.reset();
        if effects.gate.on.load(Relaxed) {
            effects.gate.add_reduction(effects.gate.range.get());
        }
    }

    /// Forgets what was heard.
    pub fn reset(&mut self) {
        if !self.fresh {
            self.noise.reset();
            (self.gate, self.bands, self.compressor) = Self::usual(self.gate.rate);
            (self.resting, self.fresh) = (true, true);
        }
    }

    /// The channels are turned down together, so that the sound stays in its place. `audio` has a buffer for each pair.
    /// `equalized` gets it as it leaves the equalizer.
    pub fn run(
        &mut self,
        effects: &Effects,
        audio: &mut [Box<[Frame]>],
        frames: usize,
        equalized: impl FnOnce(&[Box<[Frame]>]),
    ) {
        let Effects { gate, equalizer: eq, compressor, .. } = effects;
        let fresh = std::mem::take(&mut self.fresh);
        self.noise.run(&effects.noise, effects.noise.on.load(Relaxed), fresh, audio, frames);
        audio.iter().for_each(|pair| effects.add_peak(peaks(&pair[..frames])));
        let on = [&gate.on, &eq.on, &compressor.on].map(|on| on.load(Relaxed));
        if self.resting && on == [false; 3] {
            equalized(audio);
            return;
        }
        if fresh && on[0] {
            // starting open would let noise through
            (self.gate.open, self.gate.gain) = (false, gain(-gate.range.get()));
        }
        self.gate.run(gate, on[0], audio, frames);

        for (band, (shape, [level, hz, q])) in self.bands.iter_mut().zip(eq.stages()) {
            band.run(shape, [if on[1] { level } else { 0.0 }, hz, q], fresh, audio, frames);
        }
        equalized(audio);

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

#[derive(Clone, Copy, PartialEq, Debug)]
enum Shape {
    /// Takes away what's below
    Cut,
    Low,
    Peak,
    High,
    /// Takes away what's above
    Top,
}

/// A second-order filter in the trapezoidal state-variable form, which stays stable while its settings move.
/// (Andrew Simper, "Solving the continuous SVF equations using trapezoidal integration and equivalent currents")
struct Band {
    shape: Shape,
    rate: f32,
    /// Its gain in dB (or how much of a cut there is, 0 to 1), frequency and Q
    now: [f32; 3],
    /// Of each pair
    state: [[[f32; 2]; 2]; PAIRS],
    /// a1, a2, a3, then how much of the input, band and low go into the output
    factors: [f32; 6],
}

impl Band {
    fn new(rate: f32) -> Self {
        Self { shape: Shape::Peak, rate, now: [0.0, 1000.0, 1.0], state: Default::default(), factors: [0.0; 6] }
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
            Shape::Top => (g, 1.0 / q, [1.0 - level, 0.0, level]),
        };
        let a1 = 1.0 / (1.0 + g * (g + k));
        self.factors = [a1, g * a1, g * g * a1, out[0], out[1], out[2]];
    }

    fn run(&mut self, shape: Shape, wanted: [f32; 3], jump: bool, audio: &mut [Box<[Frame]>], frames: usize) {
        let mut wanted = wanted;
        if self.shape != shape {
            if self.now[0] == 0.0 || jump {
                self.shape = shape;
            } else {
                // it has to do nothing before it can become another one
                wanted[0] = 0.0;
            }
        }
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

/// Turns peaks down at once, as looking ahead would need a delay, and lets go slowly.
pub(crate) struct Limiting {
    rate: f32,
    /// How much is taken away, 0 to 1. The gain itself would stop just before 1, as so small steps get lost in it.
    less: f32,
    /// Where the ceiling is now, on its way to where it's wanted. None while there is none.
    ceiling: Option<f32>,
    /// Nothing was heard yet, so the ceiling needn't glide
    fresh: bool,
}

impl Limiting {
    pub fn new(rate: u32) -> Self {
        Self { rate: rate as f32, less: 0.0, ceiling: None, fresh: true }
    }

    /// The channels are turned down together.
    pub fn run(&mut self, settings: &Limiter, audio: &mut [Box<[Frame]>], frames: usize) {
        let fresh = std::mem::take(&mut self.fresh);
        let on = settings.on.load(Relaxed);
        if !on {
            self.ceiling = None;
            if self.less == 0.0 {
                return;
            }
        }
        let wanted = gain(settings.ceiling.get());
        if on && self.ceiling.is_none() {
            // comes down from the loudest there is, which can't be heard as a jump
            let highest = (0..frames).map(|i| peak(audio, i)).fold(wanted, f32::max);
            self.ceiling = Some(if fresh { wanted } else { highest.min(gain(24.0)) });
        }
        let release = if on { settings.release.get() / 1000.0 } else { GLIDE };
        let (release, glide) = (keep(release, self.rate), 1.0 - keep(GLIDE, self.rate));
        let mut most = 0f32;
        for i in 0..frames {
            let wanted = match &mut self.ceiling {
                Some(ceiling) => {
                    *ceiling += (wanted - *ceiling) * glide;
                    if (*ceiling - wanted).abs() < wanted * 1e-3 {
                        *ceiling = wanted;
                    }
                    let peak = peak(audio, i);
                    if peak > *ceiling { 1.0 - *ceiling / peak } else { 0.0 }
                }
                None => 0.0,
            };
            self.less = (self.less * release).max(wanted);
            if self.less < 1e-5 {
                self.less = 0.0;
            }
            most = most.max(self.less);
            if self.less > 0.0 {
                turn(audio, i, 1.0 - self.less);
            }
        }
        settings.add_reduction(-decibels(1.0 - most));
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
            chain.run(effects, &mut pairs, block.len(), |_| ());
            block.copy_from_slice(&pairs[0]);
        }
    }
    fn through(effects: &Effects, mut audio: Vec<Frame>) -> Vec<Frame> {
        run(&mut Chain::new(RATE as u32, 0), effects, &mut audio);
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
        let bands: [(&str, Set); 12] = [
            ("low", |e, db| e.low_gain.set(db)),
            ("high", |e, db| e.high_gain.set(db)),
            ("mid", |e, db| {
                e.mid_gain.set(db);
                e.mid_q.set(2.0);
            }),
            ("cut", |e, _| e.cutting.store(true, Relaxed)),
            ("steep cut", |e, _| {
                e.cutting.store(true, Relaxed);
                e.cut_steep.store(true, Relaxed);
                e.cut.set(300.0);
            }),
            ("high cut", |e, _| {
                e.high_cutting.store(true, Relaxed);
                e.high_cut.set(5000.0);
            }),
            ("steep high cut", |e, _| {
                e.high_cutting.store(true, Relaxed);
                e.high_cut_steep.store(true, Relaxed);
                e.high_cut.set(5000.0);
            }),
            ("low mid", |e, db| e.low_mid_gain.set(db)),
            ("bells", |e, db| {
                e.low_bell.store(true, Relaxed);
                e.high_bell.store(true, Relaxed);
                e.low_gain.set(db);
                e.high_gain.set(-db);
                e.high_q.set(3.0);
            }),
            ("narrow bell", |e, db| {
                e.mid_gain.set(db);
                e.mid_q.set(16.0);
            }),
            ("shelves of other widths", |e, db| {
                e.low_gain.set(db);
                e.low_q.set(0.4);
                e.high_gain.set(-db);
                e.high_q.set(1.5);
            }),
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
    fn bells_can_be_narrower_than_shelves() {
        let e = Equalizer::default();
        e.low_gain.set(18.0);
        let curve = || [100.0, 140.0, 150.0, 170.0].map(|hz| e.response(hz, RATE));
        e.low_q.set(STEEPEST_SHELF);
        let shelf = curve();
        e.low_q.set(100.0);
        assert_eq!((e.low_q.get(), curve()), (16.0, shelf));
        e.low_bell.store(true, Relaxed);
        assert!((e.response(150.0, RATE) - 18.0).abs() < 0.05);
        // a third of an octave away there's little of it left
        assert!(e.response(150.0 * 2f32.powf(1.0 / 3.0), RATE) < 5.0);
    }

    #[test]
    fn each_band_has_its_part_in_the_curve() {
        let e = Equalizer::default();
        e.cutting.store(true, Relaxed);
        e.low_mid_gain.set(6.0);
        e.high_gain.set(-9.0);
        for hz in [30.0, 400.0, 5000.0] {
            let parts = e.responses(hz, RATE);
            assert_eq!(parts.iter().sum::<f32>(), e.response(hz, RATE));
            assert_eq!([parts[1], parts[3], parts[5]], [0.0; 3]);
        }
        assert!(e.responses(40.0, RATE)[0] < -12.0 && (e.responses(400.0, RATE)[2] - 6.0).abs() < 0.05);
        assert!((e.responses(23_000.0, RATE)[4] + 9.0).abs() < 0.05);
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
        e.cut_steep.store(true, Relaxed);
        near(e.response(80.0, RATE), -3.01);
        near(e.response(40.0, RATE), -24.1);
        e.cutting.store(false, Relaxed);
        e.high_cutting.store(true, Relaxed);
        e.high_cut.set(1000.0);
        near(e.response(1000.0, RATE), -3.01);
        near(e.response(100.0, RATE), 0.0);
        e.high_cut_steep.store(true, Relaxed);
        near(e.response(1000.0, RATE), -3.01);
        // a band that's off leaves everything as it is
        let e = Equalizer::default();
        for (on, gain) in [
            (&e.low_on, &e.low_gain),
            (&e.low_mid_on, &e.low_mid_gain),
            (&e.mid_on, &e.mid_gain),
            (&e.high_on, &e.high_gain),
        ] {
            gain.set(12.0);
            on.store(false, Relaxed);
        }
        [30.0, 400.0, 2500.0, 15_000.0].iter().for_each(|hz| assert_eq!(e.response(*hz, RATE), 0.0));
        e.reset();
        assert!(e.low_on.load(Relaxed) && e.low_gain.get() == 0.0);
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
    fn a_gate_without_sound_is_closed() {
        let effects = Effects::default();
        let mut chain = Chain::new(48_000, 0);
        chain.rest(&effects);
        assert_eq!(effects.gate.take_reduction(), 0.0);
        effects.gate.on.store(true, Relaxed);
        chain.rest(&effects);
        assert_eq!(effects.gate.take_reduction(), 40.0);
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
        let changes: [(&str, Change); 14] = [
            ("gate", |e, on| e.gate.on.store(on, Relaxed)),
            ("equalizer", |e, on| e.equalizer.on.store(on, Relaxed)),
            ("cut", |e, on| e.equalizer.cutting.store(on, Relaxed)),
            ("low", |e, on| e.equalizer.low_gain.set(if on { 12.0 } else { -12.0 })),
            ("frequency", |e, on| e.equalizer.mid.set(if on { 100.0 } else { 12_000.0 })),
            ("q", |e, on| e.equalizer.mid_q.set(if on { 0.3 } else { 16.0 })),
            ("shelf or bell", |e, on| e.equalizer.low_bell.store(on, Relaxed)),
            ("a band's switch", |e, on| e.equalizer.low_on.store(on, Relaxed)),
            ("low mid", |e, on| e.equalizer.low_mid_gain.set(if on { 12.0 } else { -12.0 })),
            ("slope", |e, on| e.equalizer.cut_steep.store(on, Relaxed)),
            ("high cut", |e, on| e.equalizer.high_cutting.store(on, Relaxed)),
            ("high slope", |e, on| {
                e.equalizer.high_cutting.store(true, Relaxed);
                e.equalizer.high_cut_steep.store(on, Relaxed);
            }),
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
            // near the tone, where it does most
            effects.equalizer.low_mid.set(100.0);
            effects.equalizer.high_cut.set(1000.0);
            // closes on this tone, fully
            effects.gate.threshold.set(0.0);
            let mut chain = Chain::new(RATE as u32, 0);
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
    fn a_band_becomes_what_was_chosen() {
        let effects = Effects::default();
        let e = &effects.equalizer;
        e.on.store(true, Relaxed);
        e.low.set(1000.0);
        e.low_gain.set(12.0);
        let mut chain = Chain::new(RATE as u32, 0);
        for bell in [false, true, false] {
            e.low_bell.store(bell, Relaxed);
            let mut audio = tone(100.0, 0.05, 2.0);
            run(&mut chain, &effects, &mut audio);
            let got = level(&audio) - level(&tone(100.0, 0.05, 2.0));
            assert!((got - e.response(100.0, RATE)).abs() < 0.05, "{bell}: {got}");
        }
    }

    #[test]
    fn nonsense_passes_by() {
        let effects = Effects::default();
        [&effects.gate.on, &effects.equalizer.on, &effects.compressor.on].iter().for_each(|on| on.store(true, Relaxed));
        effects.equalizer.cutting.store(true, Relaxed);
        effects.equalizer.low_gain.set(18.0);
        effects.equalizer.high_gain.set(18.0);
        let mut chain = Chain::new(RATE as u32, 0);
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
        let mut chain = Chain::new(RATE as u32, 0);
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
        let mut chain = Chain::new(RATE as u32, 0);
        for (what, level) in [("speech", 0.3), ("silence", 0.0)] {
            let mut audio = tone(300.0, level, 10.0);
            let start = std::time::Instant::now();
            run(&mut chain, &effects, &mut audio);
            println!("{what}: {:.3}% of a core for one input", start.elapsed().as_secs_f64() * 10.0);
        }
    }

    fn limited(limiting: &mut Limiting, limiter: &Limiter, audio: &mut [Frame]) {
        for block in audio.chunks_mut(480) {
            let mut pairs = [Box::from(&*block)];
            limiting.run(limiter, &mut pairs, block.len());
            block.copy_from_slice(&pairs[0]);
        }
    }
    fn highest(audio: &[Frame]) -> f32 {
        audio.iter().flatten().fold(0.0, |m, s| m.max(s.abs()))
    }

    #[test]
    fn a_limiter_lets_nothing_above_its_ceiling() {
        let limiter = Limiter::default();
        limiter.on.store(true, Relaxed);
        limiter.ceiling.set(-6.0);
        let ceiling = gain(-6.0);
        // from the first sample, also for a single one that's far too loud
        let mut audio = tone(440.0, 0.4, 1.5);
        audio[10_000] = [7.0, -0.1];
        let before = audio.clone();
        limited(&mut Limiting::new(RATE as u32), &limiter, &mut audio);
        assert!(highest(&audio) <= ceiling * 1.0001);
        assert_eq!(audio[..10_000], before[..10_000], "what's below isn't touched");
        assert!((audio[10_000][1] / audio[10_000][0] + 0.1 / 7.0).abs() < 1e-5, "the balance stays");
        assert!((limiter.take_reduction() - 22.9).abs() < 0.1);
        // and lets go again: 100 ms later about a third is left
        let left = 1.0 - audio[14_830][0] / before[14_830][0];
        assert!((0.25..0.45).contains(&left), "{left}");
        assert_eq!(audio.last(), before.last());
        // completely, also when that's slowest
        limiter.release.set(2000.0);
        let mut slow = Limiting::new(96_000);
        limited(&mut slow, &limiter, &mut [[1.0; 2]; 480]);
        (0..60).for_each(|_| limited(&mut slow, &limiter, &mut vec![[0.1; 2]; 48_000]));
        assert_eq!(slow.less, 0.0);
    }

    #[test]
    fn switching_a_limiter_doesnt_click() {
        let limiter = Limiter::default();
        limiter.ceiling.set(-12.0);
        let mut limiting = Limiting::new(RATE as u32);
        let mut audio = tone(100.0, 0.9, 1.5);
        let third = audio.len() / 3;
        for (i, part) in audio.chunks_mut(third).enumerate() {
            limiter.on.store(i == 1, Relaxed);
            limited(&mut limiting, &limiter, part);
        }
        // a sine of 100 Hz moves by 1.3 % of its peak at most
        let steps = audio.windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0, f32::max);
        assert!(steps < 0.9 * 0.02, "{steps}");
        assert!(highest(&audio[2 * third - 4800..2 * third]) <= gain(-12.0) * 1.0001);
        assert_eq!(*audio.last().unwrap(), *tone(100.0, 0.9, 1.5).last().unwrap(), "off, it does nothing");
    }
}

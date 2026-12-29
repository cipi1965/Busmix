//! Takes the noise away from a voice, with RNNoise: a small neural network that knows what voices sound like. It looks
//! at 10 ms at a time, and what comes out is one of those late, so there's a delay of two.
//! (Jean-Marc Valin, "A hybrid DSP/deep learning approach to real-time full-band speech enhancement")

use crate::effects::{GLIDE, NoiseRemoval, gain, keep};
use crate::{CHANNELS, Frame};
use nnnoiseless::{DenoiseState, RnnModel};
use std::cell::Cell;
use std::sync::LazyLock;

const FRAME: usize = DenoiseState::FRAME_SIZE;
/// It was made for samples of this size
const FULL: f32 = 32768.0;
/// Rates from here on are halved for it, as it was made for 48 kHz. 44.1 kHz is near enough.
const HALVED: u32 = 72_000;
/// Of the filters that halve and double the rate: they leave what's below 20 kHz as it is, at 96 kHz
const TAPS: usize = 47;

static MODEL: LazyLock<RnnModel> = LazyLock::new(RnnModel::default);

/// How many samples late the sound is
pub(crate) fn delay(rate: u32) -> usize {
    if rate < HALVED { 2 * FRAME } else { 2 * 2 * FRAME + TAPS - 1 }
}

pub(crate) struct Denoising {
    rate: u32,
    channels: Box<[Channel]>,
    /// The channels it had last
    used: usize,
    /// How much of the clean sound there is, instead of the one that came in
    mix: f32,
    running: bool,
    /// Samples until there's clean sound
    left: usize,
}

impl Denoising {
    /// `place` is another number for each strip: they take turns, so that not all have their work in the same block.
    pub fn new(rate: u32, place: usize) -> Self {
        let channel = |i: usize| Channel::new(rate, (place * CHANNELS + i) * 297 % FRAME);
        Self { rate, channels: (0..CHANNELS).map(channel).collect(), used: 0, mix: 0.0, running: false, left: 0 }
    }

    /// The library keeps tables for each thread, and makes them when it's first used there. To be called at the start
    /// of a stream, where that can't be heard.
    pub fn prepare(&mut self) {
        thread_local!(static READY: Cell<bool> = const { Cell::new(false) });
        if !READY.replace(true) {
            let model = &mut self.channels[0].model;
            model.process_frame(&mut [0.0; FRAME], &[0.0; FRAME]);
        }
    }

    /// Forgets what was heard.
    pub fn reset(&mut self) {
        (self.mix, self.running) = (0.0, false);
    }

    /// With `jump`, there's silence until there's clean sound, instead of the one that came in.
    pub fn run(&mut self, settings: &NoiseRemoval, on: bool, jump: bool, audio: &mut [Box<[Frame]>], frames: usize) {
        if !on && self.mix == 0.0 {
            self.running = false;
            return;
        }
        let used = 2 * audio.len();
        if !self.running || self.used != used {
            self.channels[..used].iter_mut().for_each(Channel::restart);
            if !self.running {
                (self.mix, self.left) = if jump { (1.0, 0) } else { (0.0, delay(self.rate)) };
            }
            (self.running, self.used) = (true, used);
        }
        let leave = gain(-settings.amount.get());
        let glide = 1.0 - keep(GLIDE, self.rate as f32);
        let (mut mix, mut left) = (self.mix, self.left);
        for (pair, channels) in audio.iter_mut().zip(self.channels.chunks_mut(2)) {
            (mix, left) = (self.mix, self.left);
            for frame in &mut pair[..frames] {
                let wanted = if on && left == 0 { 1.0 } else { 0.0 };
                left = left.saturating_sub(1);
                mix += (wanted - mix) * glide;
                if (mix - wanted).abs() < 1e-4 {
                    mix = wanted;
                }
                for (sample, channel) in frame.iter_mut().zip(channels.iter_mut()) {
                    let clean = channel.next(*sample, leave);
                    *sample += (clean - *sample) * mix;
                }
            }
        }
        (self.mix, self.left) = (mix, left);
    }
}

struct Channel {
    model: Box<DenoiseState<'static>>,
    /// What comes in, what went in before that, and what comes out
    input: [f32; FRAME],
    before: [f32; FRAME],
    output: [f32; FRAME],
    at: usize,
    start: usize,
    /// The model still has something old in it
    stale: bool,
    halves: Option<Halves>,
}

impl Channel {
    fn new(rate: u32, start: usize) -> Self {
        Self {
            model: DenoiseState::with_model(&MODEL),
            input: [0.0; FRAME],
            before: [0.0; FRAME],
            output: [0.0; FRAME],
            at: start,
            start,
            stale: true,
            halves: (rate >= HALVED).then(Halves::new),
        }
    }

    fn restart(&mut self) {
        [&mut self.input, &mut self.before, &mut self.output].iter_mut().for_each(|b| b.fill(0.0));
        (self.at, self.stale) = (self.start, true);
        self.halves.iter_mut().for_each(Halves::restart);
    }

    /// Takes a sample and gives a clean one from before, with `leave` of the noise still in it.
    fn next(&mut self, sample: f32, leave: f32) -> f32 {
        // nonsense from a device could stay in the network for good
        let sample = if sample.is_finite() { sample.clamp(-1e3, 1e3) } else { 0.0 };
        let Some(mut halves) = self.halves.take() else { return self.step(sample, leave) };
        let clean = halves.next(sample, |half| self.step(half, leave));
        self.halves = Some(halves);
        clean
    }

    fn step(&mut self, sample: f32, leave: f32) -> f32 {
        let clean = self.output[self.at];
        self.input[self.at] = sample * FULL;
        self.at += 1;
        if self.at == FRAME {
            self.at = 0;
            self.model.process_frame(&mut self.output, &self.input);
            if std::mem::take(&mut self.stale) {
                self.output.fill(0.0);
            }
            for (out, before) in self.output.iter_mut().zip(&self.before) {
                *out = (*out + (before - *out) * leave) / FULL;
            }
            std::mem::swap(&mut self.before, &mut self.input);
        }
        clean
    }
}

/// Halves the rate of a sound, and doubles that of what's made of it.
struct Halves {
    taps: [f32; TAPS],
    down: Line,
    up: Line,
    odd: bool,
}

impl Halves {
    fn new() -> Self {
        // a sinc that ends at a quarter of the rate, with a Blackman window
        let taps: [f32; TAPS] = std::array::from_fn(|i| {
            use std::f64::consts::PI;
            let x = i as f64 - (TAPS / 2) as f64;
            let sinc = if x == 0.0 { 0.5 } else { (PI * x / 2.0).sin() / (PI * x) };
            let turn = 2.0 * PI * (i + 1) as f64 / (TAPS + 1) as f64;
            (sinc * (0.42 - 0.5 * turn.cos() + 0.08 * (2.0 * turn).cos())) as f32
        });
        let sum: f32 = taps.iter().sum();
        Self { taps: taps.map(|t| t / sum), down: Line::default(), up: Line::default(), odd: false }
    }
    fn restart(&mut self) {
        (self.down, self.up, self.odd) = (Line::default(), Line::default(), false);
    }
    fn next(&mut self, sample: f32, between: impl FnOnce(f32) -> f32) -> f32 {
        self.down.push(sample);
        // every other one is nothing, so the rest is twice as much
        let half = if self.odd { 0.0 } else { 2.0 * between(self.down.sum(&self.taps)) };
        self.odd = !self.odd;
        self.up.push(half);
        self.up.sum(&self.taps)
    }
}

/// The last samples, twice, so that they're always there in one piece
struct Line {
    samples: [f32; 2 * TAPS],
    at: usize,
}

impl Default for Line {
    fn default() -> Self {
        Self { samples: [0.0; 2 * TAPS], at: 0 }
    }
}

impl Line {
    fn push(&mut self, sample: f32) {
        (self.samples[self.at], self.samples[self.at + TAPS]) = (sample, sample);
        self.at = (self.at + 1) % TAPS;
    }
    fn sum(&self, taps: &[f32; TAPS]) -> f32 {
        self.samples[self.at..][..TAPS].iter().zip(taps).map(|(s, t)| s * t).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Something like a voice: a low tone with its harmonics that glides and comes in syllables, for a second, and
    /// then nothing for one
    fn voice(rate: u32) -> Vec<f32> {
        let mut turn = 0.0f64;
        let sample = |i: usize| {
            let t = i as f64 / rate as f64;
            turn += (140.0 + 30.0 * (t * 5.0).sin()) / rate as f64;
            let harmonics = (1..20).map(|n| (turn * n as f64 * std::f64::consts::TAU).sin() / n as f64).sum::<f64>();
            let syllables = (t * 4.0 * std::f64::consts::PI).sin().abs();
            if t % 2.0 < 1.0 { (0.15 * harmonics * syllables) as f32 } else { 0.0 }
        };
        (0..6 * rate as usize).map(sample).collect()
    }
    fn hiss(level: f32, length: usize) -> impl Iterator<Item = f32> {
        let mut state = 1u32;
        std::iter::repeat_with(move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state as f32 / u32::MAX as f32 - 0.5) * 2.0 * level
        })
        .take(length)
    }
    fn through(rate: u32, amount: f32, block: usize, sound: &[f32]) -> Vec<f32> {
        let settings = NoiseRemoval::default();
        settings.amount.set(amount);
        let mut denoising = Denoising::new(rate, 3);
        let mut out = vec![];
        for (n, part) in sound.chunks(block).enumerate() {
            let mut audio = [part.iter().map(|s| [*s, -*s]).collect::<Box<[Frame]>>()];
            denoising.run(&settings, true, n == 0, &mut audio, part.len());
            out.extend(audio[0].iter().map(|f| f[0]));
        }
        out
    }
    fn level(sound: &[f32]) -> f32 {
        10.0 * (sound.iter().map(|s| s * s).sum::<f32>() / sound.len() as f32).max(1e-20).log10()
    }

    #[test]
    fn noise_goes_and_the_voice_stays() {
        for rate in [44_100, 48_000, 96_000] {
            let second = rate as usize;
            let voice = voice(rate);
            let noisy: Vec<f32> = voice.iter().zip(hiss(0.01, voice.len())).map(|(v, n)| v + n).collect();
            let clean = through(rate, 60.0, 128, &noisy);
            // in the third pause, after the last sound has faded
            let pause = 5 * second + second / 2..6 * second;
            let less = level(&noisy[pause.clone()]) - level(&clean[pause]);
            assert!(less > 15.0, "{rate} Hz: {less} dB less");
            // the voice before, as much later as we say
            let spoken = &voice[4 * second..5 * second];
            let heard = &clean[4 * second + delay(rate)..][..second];
            let error: Vec<f32> = spoken.iter().zip(heard).map(|(a, b)| a - b).collect();
            let error = level(&error) - level(spoken);
            assert!(error < -8.0, "{rate} Hz: {error} dB");
        }
    }

    #[test]
    fn with_nothing_to_take_away_its_only_late() {
        for rate in [48_000, 96_000] {
            let sound: Vec<f32> =
                (0..rate as usize).map(|i| (i as f32 * 1000.0 / rate as f32 * std::f32::consts::TAU).sin()).collect();
            // blocks of any size, and none of the noise taken away
            for block in [32, 480, 777] {
                let out = through(rate, 0.0, block, &sound);
                let late = delay(rate);
                assert!(out[..late - TAPS].iter().all(|s| *s == 0.0));
                let worst = sound.iter().zip(&out[late..]).skip(TAPS).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(worst < 2e-3, "{rate} Hz in {block}: {worst}");
            }
        }
    }

    #[test]
    fn switching_doesnt_click_and_nonsense_passes_by() {
        let settings = NoiseRemoval::default();
        let mut denoising = Denoising::new(48_000, 0);
        let tone = |i: usize| 0.3 * (i as f32 * 200.0 / 48_000.0 * std::f32::consts::TAU).sin();
        let mut last = 0.0;
        let steepest = 0.3 * 200.0 / 48_000.0 * std::f32::consts::TAU;
        for n in 0..400 {
            let mut audio = [(0..480).map(|i| [tone(n * 480 + i); 2]).collect::<Box<[Frame]>>()];
            if n == 250 {
                audio[0][7] = [f32::NAN, f32::INFINITY];
            }
            denoising.run(&settings, (20..100).contains(&n) || n > 200, n == 0, &mut audio, 480);
            for frame in audio[0].iter().filter(|_| n < 250) {
                assert!((frame[0] - last).abs() < 3.0 * steepest, "in block {n}");
                last = frame[0];
            }
            assert!(n < 254 || audio[0].iter().flatten().all(|s| s.is_finite()));
            if n == 199 {
                assert!(denoising.mix == 0.0 && audio[0][5] == [tone(n * 480 + 5); 2]);
            }
        }
    }
}

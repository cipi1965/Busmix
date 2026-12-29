//! A strip's way out of the mixer and back in, to a device or another program: after its effects, before its plugins.

use crate::controls::Level;
use crate::engine::{MAX_BLOCK, RAMP, peaks, step};
use crate::insert::Seam;
use crate::{Frame, Tap, tap::add_part};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

/// What's set and read of it, from any thread.
pub struct Detour {
    /// Whether the strip plays what comes back. Its sound goes out either way, so that switching is heard at once.
    pub on: AtomicBool,
    /// While nothing can come back, the strip is silent, instead of playing its own sound
    pub silent: AtomicBool,
    pub send: Level,
    pub back: Level,
    /// There should be a way back
    returns: AtomicBool,
    delay: AtomicU32,
}

/// How long the sound is away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delay {
    Unknown,
    Measuring,
    /// The click didn't come back
    Lost,
    /// In frames of the engine
    Frames(u32),
}

const UNKNOWN: u32 = u32::MAX;
const WANTED: u32 = u32::MAX - 1;
const MEASURING: u32 = u32::MAX - 2;
const LOST: u32 = u32::MAX - 3;

impl Default for Detour {
    fn default() -> Self {
        Self {
            on: AtomicBool::new(true),
            silent: AtomicBool::new(false),
            send: Level::default(),
            back: Level::default(),
            returns: AtomicBool::new(false),
            delay: AtomicU32::new(UNKNOWN),
        }
    }
}

impl Detour {
    pub fn reset(&self) {
        self.on.store(true, Relaxed);
        self.silent.store(false, Relaxed);
        self.send.reset();
        self.back.reset();
        self.set_returns(false);
        self.forget_delay();
    }
    /// Says whether the sound should come back. If not, the strip always plays its own.
    pub fn set_returns(&self, returns: bool) {
        self.returns.store(returns, Relaxed);
    }
    /// Sends a click and waits for it. The strip's sound doesn't go out meanwhile.
    pub fn measure(&self) {
        self.delay.store(WANTED, Relaxed);
    }
    /// It may be another one now.
    pub fn forget_delay(&self) {
        self.delay.store(UNKNOWN, Relaxed);
    }
    pub fn delay(&self) -> Delay {
        match self.delay.load(Relaxed) {
            UNKNOWN => Delay::Unknown,
            WANTED | MEASURING => Delay::Measuring,
            LOST => Delay::Lost,
            frames => Delay::Frames(frames),
        }
    }
    /// Unless it was forgotten meanwhile
    fn measured(&self, result: u32) {
        let _ = self.delay.compare_exchange(MEASURING, result, Relaxed, Relaxed);
    }
}

/// The audio side of it
pub(crate) struct Detoured {
    sent: Box<[Frame]>,
    back: Box<[Frame]>,
    /// There is something in them in this block
    pub sends: bool,
    returned: bool,
    /// Something came back in the last block
    came: bool,
    send_gain: f32,
    /// How much there is of the strip's own sound, and of what comes back
    mix: [f32; 2],
    seam: Seam,
    probe: Option<Probe>,
}

impl Detoured {
    pub fn new() -> Self {
        // only what's used of them takes memory
        let block = || -> Box<[Frame]> { vec![[0.0; 2]; MAX_BLOCK].into() };
        Self {
            sent: block(),
            back: block(),
            sends: false,
            returned: false,
            came: false,
            send_gain: 1.0,
            mix: [1.0, 0.0],
            seam: Seam::default(),
            probe: None,
        }
    }

    pub fn begin(&mut self) {
        (self.sends, self.returned) = (false, false);
    }
    /// Takes what comes back in this block from the pairs of a feed, `apart` from each other.
    pub fn take(&mut self, tap: &Tap, feed: &[Frame], pairs: usize, apart: usize, frames: usize) {
        let back = &mut self.back[..frames];
        back.fill([0.0; 2]);
        tap.each(|from, _, sides, gain| {
            if from < pairs {
                add_part(&feed[from * apart..][..frames], back.iter_mut(), sides, |_| gain);
            }
        });
        self.returned = true;
    }
    /// What goes out in this block
    pub fn sent(&self) -> &[Frame] {
        &self.sent
    }

    /// The strip isn't in use, or has more channels than can go out.
    pub fn rest(&mut self, controls: &Detour) {
        if self.probe.take().is_some() || controls.delay.load(Relaxed) == WANTED {
            let _ = controls.delay.compare_exchange(WANTED, LOST, Relaxed, Relaxed);
            controls.measured(LOST);
        }
        self.sends = false;
        self.came = false;
        self.send_gain = controls.send.target();
        self.mix = [1.0, 0.0];
        self.seam = Seam::default();
    }

    /// Sends a strip's sound out, and replaces it by what came back.
    pub fn run(&mut self, controls: &Detour, goes: bool, rate: u32, smoothing: f32, audio: &mut [Frame]) {
        let frames = audio.len();
        let target = controls.send.target();
        if goes {
            for start in (0..frames).step_by(RAMP) {
                let length = RAMP.min(frames - start);
                let (first, last) = step(&mut self.send_gain, target, smoothing);
                let slope = (last - first) / length as f32;
                let to = self.sent[start..start + length].iter_mut();
                for (i, (to, from)) in to.zip(&audio[start..]).enumerate() {
                    let gain = first + slope * (i + 1) as f32;
                    *to = [from[0] * gain, from[1] * gain];
                }
            }
        } else {
            self.send_gain = target;
        }
        if controls.delay.load(Relaxed) == WANTED {
            let started = controls.delay.compare_exchange(WANTED, MEASURING, Relaxed, Relaxed).is_ok();
            self.probe = started.then(Probe::default);
        }
        if let Some(probe) = &mut self.probe {
            let both = goes && self.returned && controls.delay.load(Relaxed) == MEASURING;
            let result = if both { probe.run(rate, target, &mut self.sent[..frames], &self.back) } else { Some(LOST) };
            if let Some(result) = result {
                controls.measured(result);
                self.probe = None;
            }
        }
        if goes {
            controls.send.add_peaks(0, peaks(&self.sent[..frames]));
            self.sends = true;
        }

        let (on, back) = (controls.on.load(Relaxed) && controls.returns.load(Relaxed), controls.back.target());
        if self.returned {
            controls.back.add_peaks(0, peaks(&self.back[..frames]).map(|p| p * back));
        }
        let wanted = match () {
            _ if on && self.returned => [0.0, back],
            _ if on && controls.silent.load(Relaxed) => [0.0, 0.0],
            _ => [1.0, 0.0],
        };
        // what comes back starts or ends all at once, so there's nothing to fade
        let jump = self.returned != std::mem::replace(&mut self.came, self.returned);
        if jump {
            self.mix = wanted;
        }
        if self.mix != [1.0, 0.0] || wanted != [1.0, 0.0] {
            for start in (0..frames).step_by(RAMP) {
                let length = RAMP.min(frames - start);
                let [dry, wet] = &mut self.mix;
                let (dry, wet) = (step(dry, wanted[0], smoothing), step(wet, wanted[1], smoothing));
                let slopes = [dry, wet].map(|(first, last)| (last - first) / length as f32);
                let back = &self.back[start..start + length];
                for (i, (own, back)) in audio[start..start + length].iter_mut().zip(back).enumerate() {
                    let at = (i + 1) as f32;
                    let (dry, mut wet) = (dry.0 + slopes[0] * at, wet.0 + slopes[1] * at);
                    if !self.returned {
                        // what's there is from an earlier block
                        wet = 0.0;
                    }
                    *own = [own[0] * dry + back[0] * wet, own[1] * dry + back[1] * wet];
                }
            }
        }
        self.seam.run(jump, rate, audio);
    }
}

/// Finds out how long a click is away.
#[derive(Default)]
struct Probe {
    count: u32,
    /// The loudest while nothing went out
    noise: f32,
    /// When it came back, and the highest of it since, with its place
    found: Option<(u32, f32, u32)>,
}

impl Probe {
    /// In milliseconds: silence before the click, so that what's still away comes back, and how long to wait for it
    const QUIET: u32 = 500;
    const WAIT: u32 = 1000;
    const LOUD: f32 = 0.5;

    /// Gives the result when there is one.
    fn run(&mut self, rate: u32, gain: f32, sent: &mut [Frame], back: &[Frame]) -> Option<u32> {
        let ms = |ms: u32| rate * ms / 1000;
        let (quiet, length) = (ms(Self::QUIET), rate / 2000);
        for (to, from) in sent.iter_mut().zip(back) {
            let since = self.count.checked_sub(quiet);
            let click = since.filter(|s| *s <= length).map_or(0.0, |s| {
                let half = (s as f32 / length as f32 * std::f32::consts::PI).sin();
                half * half * Self::LOUD * gain
            });
            *to = [click; 2];
            let level = from[0].abs().max(from[1].abs());
            match (since, &mut self.found) {
                (None, _) if self.count > quiet / 2 => self.noise = self.noise.max(level),
                (None, _) => {}
                (Some(since), None) => {
                    if level > self.noise * 2.0 + 0.002 {
                        self.found = Some((since, level, since));
                    } else if since > ms(Self::WAIT) {
                        return Some(LOST);
                    }
                }
                (Some(since), Some((first, highest, at))) => {
                    if level > *highest {
                        (*highest, *at) = (level, since);
                    }
                    if since - *first > 2 * length {
                        // from the middle of one to the middle of the other
                        return Some(at.saturating_sub(length / 2));
                    }
                }
            }
            self.count += 1;
        }
        None
    }
}

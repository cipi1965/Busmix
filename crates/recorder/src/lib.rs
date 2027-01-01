//! Writes sound into files while it's playing. The audio thread only puts it into memory, and a thread of its own does
//! everything else: a slow disk is never heard.

mod flac;
mod length;
mod mp3;
mod opus;
mod recording;
mod wav;

pub use length::length;
pub use recording::{Progress, Recording, Tap};

use std::fs::File;
use std::io;

pub type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Wav,
    Flac,
    Opus,
    Mp3,
}

impl Kind {
    pub const ALL: [Self; 4] = [Self::Wav, Self::Flac, Self::Opus, Self::Mp3];

    pub fn name(self) -> &'static str {
        match self {
            Self::Wav => "WAV",
            Self::Flac => "FLAC",
            Self::Opus => "Opus",
            Self::Mp3 => "MP3",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::Opus => "opus",
            Self::Mp3 => "mp3",
        }
    }
    /// What there is to choose from: bits, where 32 are floating point, or kbit/s for each pair of channels. A single one needs
    /// half of that
    pub fn qualities(self) -> &'static [u32] {
        match self {
            Self::Wav => &[16, 24, 32],
            Self::Flac => &[16, 24],
            Self::Opus => &[96, 128, 192, 256],
            Self::Mp3 => &[128, 192, 256, 320],
        }
    }
    pub fn usual_quality(self) -> u32 {
        match self {
            Self::Wav | Self::Flac => 24,
            Self::Opus => 192,
            Self::Mp3 => 320,
        }
    }
    /// Whether every sample is kept
    pub fn is_exact(self) -> bool {
        matches!(self, Self::Wav | Self::Flac)
    }
    pub fn fits(self, channels: usize) -> bool {
        self != Self::Mp3 || channels <= 2
    }
    /// The sample rate a file has, if the sound has this one
    pub fn rate(self, rate: u32) -> u32 {
        match self {
            Self::Wav | Self::Flac => rate,
            Self::Opus => 48_000,
            Self::Mp3 if rate.is_multiple_of(44_100) => 44_100,
            Self::Mp3 => 48_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub kind: Kind,
    /// One of [`Kind::qualities`]
    pub quality: u32,
}

impl Default for Format {
    fn default() -> Self {
        Self::of(Kind::Wav)
    }
}

impl Format {
    pub fn of(kind: Kind) -> Self {
        Self { kind, quality: kind.usual_quality() }
    }
    pub fn check(self, channels: usize) -> Result<()> {
        let name = self.kind.name();
        if !self.kind.qualities().contains(&self.quality) {
            return Err(format!("{name} can have {:?}, not {}", self.kind.qualities(), self.quality));
        }
        if self.kind.fits(channels) { Ok(()) } else { Err(format!("{name} can only have 1 or 2 channels")) }
    }
    /// Such as `24 bit` or `320 kbit/s`
    pub fn quality_name(self) -> String {
        match (self.kind.is_exact(), self.quality) {
            (true, 32) => "32 bit float".into(),
            (true, bits) => format!("{bits} bit"),
            (false, rate) => format!("{rate} kbit/s"),
        }
    }
    /// About how many bytes a second takes. Nobody knows that of FLAC before: it's taken for 60 % of WAV.
    pub fn bytes_per_second(self, channels: usize, rate: u32) -> f64 {
        let exact = channels as f64 * rate as f64 * self.quality as f64 / 8.0;
        match self.kind {
            Kind::Wav => exact,
            Kind::Flac => 0.6 * exact,
            Kind::Opus | Kind::Mp3 => channels as f64 / 2.0 * self.quality as f64 * 125.0,
        }
    }
}

/// What the channels of a sound are. With 4 there's no usual order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channels {
    pub count: usize,
    /// Of 8, those at the sides come before those at the back
    pub sides_first: bool,
}

impl Channels {
    /// Which of them each channel of a WAV or FLAC file is: L R C LFE, back, sides
    fn in_film_order(self) -> Vec<usize> {
        match (self.count, self.sides_first) {
            (8, true) => vec![0, 1, 2, 3, 6, 7, 4, 5],
            (count, _) => (0..count).collect(),
        }
    }
    /// The same for Opus: L C R, sides, back, LFE
    fn in_vorbis_order(self) -> Vec<usize> {
        match (self.count, self.sides_first) {
            (6, _) => vec![0, 2, 1, 4, 5, 3],
            (8, true) => vec![0, 2, 1, 4, 5, 6, 7, 3],
            (8, false) => vec![0, 2, 1, 6, 7, 4, 5, 3],
            (count, _) => (0..count).collect(),
        }
    }
}

/// Writes a file. Samples come as they are in the mixer, all channels of a frame one after the other.
trait Writer: Send {
    fn write(&mut self, samples: &[f32]) -> io::Result<()>;
    /// Makes what's there so far a file that can be opened.
    fn keep(&mut self) -> io::Result<()>;
    /// Nothing comes after it.
    fn finish(&mut self) -> io::Result<()>;
}

fn writer(file: File, format: Format, channels: Channels, rate: u32) -> io::Result<Box<dyn Writer>> {
    Ok(match format.kind {
        Kind::Wav => Box::new(wav::Wav::new(file, format.quality, channels, rate)?),
        Kind::Flac => Box::new(flac::Flac::new(file, format.quality, channels, rate)?),
        Kind::Opus => Box::new(opus::Opus::new(file, format.quality, channels, rate)?),
        Kind::Mp3 => Box::new(mp3::Mp3::new(file, format.quality, channels.count, rate)?),
    })
}

/// Floating point to whole numbers of 16 or 24 bits
struct Rounding {
    scale: f32,
    /// 16 bits get noise of the size of a step, as quiet sounds would be distorted without
    dithers: bool,
    random: u32,
}

impl Rounding {
    fn new(bits: u32) -> Self {
        Self { scale: (1u32 << (bits - 1)) as f32, dithers: bits == 16, random: 0x2545_f491 }
    }
    fn next(&mut self) -> f32 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        self.random as f32 / u32::MAX as f32 - 0.5
    }
    fn round(&mut self, sample: f32) -> i32 {
        let scaled = sample * self.scale;
        // silence stays that, and so does what was 16 bits before
        let noise = if self.dithers && scaled.fract() != 0.0 { self.next() + self.next() } else { 0.0 };
        (scaled + noise).round().clamp(-self.scale, self.scale - 1.0) as i32
    }
}

/// Another sample rate, for formats that don't have all
struct Resampling {
    resampler: busmix_engine::Resampler,
    step: f64,
    fraction: f64,
    /// What comes before the first sample
    skip: usize,
    channels: usize,
}

impl Resampling {
    /// None if it's the same
    fn new(from: u32, to: u32, channels: usize) -> Option<Self> {
        if from == to {
            return None;
        }
        let (step, pairs) = (from as f64 / to as f64, channels.div_ceil(2));
        let resampler = busmix_engine::Resampler::new(busmix_engine::Quality::HIGH, step, pairs);
        let skip = (resampler.delay() as f64 / step).round() as usize;
        Some(Self { resampler, step, fraction: 0.0, skip, channels })
    }
    fn run(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        for frame in samples.chunks_exact(self.channels) {
            self.resampler.push(|pair| [frame[2 * pair], frame.get(2 * pair + 1).copied().unwrap_or_default()]);
            while self.fraction < 1.0 {
                if self.skip > 0 {
                    self.skip -= 1;
                } else {
                    let both = (0..self.channels.div_ceil(2)).flat_map(|p| self.resampler.sample(p, self.fraction));
                    out.extend(both.take(self.channels));
                }
                self.fraction += self.step;
            }
            self.fraction -= 1.0;
        }
    }
    /// What's still on its way
    fn finish(&mut self, out: &mut Vec<f32>) {
        self.run(&vec![0.0; self.channels * self.resampler.delay()], out);
    }
}

fn failed(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

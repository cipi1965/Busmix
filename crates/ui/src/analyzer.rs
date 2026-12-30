//! How a strip's sound looks: the waveform and the highest peaks on each strip, its frequencies behind the equalizer,
//! and the tab with all of that and the last seconds as a picture, from the design (FigCraft, "Meters and analyzer" and
//! "Spectrogram").

use crate::effects::{across, frequency, hertz};
use crate::look::*;
use crate::mixer::{List, Mixer};
use crate::options::{EDGE, OPTIONS, fader, link};
use busmix_io::Strip;
use busmix_io::engine::{CHANNELS, Controls, Frame, Level, STRIPS, Spot};
use gpui::{
    AnyElement, App, Bounds, Context, Corners, DispatchPhase, Div, Image, ImageFormat, IntoElement, MouseExitEvent,
    MouseMoveEvent, PathBuilder, Pixels, RenderImage, Rgba, Role, Stateful, Toggled, Window, canvas, div, fill,
    linear_color_stop, linear_gradient, point, prelude::*, px, relative, rgb, size,
};
use realfft::{RealFftPlanner, RealToComplex, num_complex::Complex};
use std::sync::Arc;
use std::time::Duration;

/// The columns of the analyzer's waveform. A strip shows the last of them.
const COLUMNS: usize = 476;
/// What they show, in seconds
const LENGTH: f32 = 10.0;
/// How many columns without sound can be the time between two large buffers
const BRIDGE: usize = 5;
/// How long the line on a meter stays, in seconds
const STAYS: f32 = 1.5;
/// What reaches 0 dB when it's rounded as it's shown, in dB
const FULL: f32 = -0.05;
/// The quietest frequency that's shown, in dB
const QUIETEST: f32 = -80.0;
/// The parts between the points of the spectrum's line
const PARTS: usize = 280;
/// The colours of the spectrogram, from the quietest to 0 dB
const COLOURS: [(f32, u32); 5] = [(0.0, TRACK), (0.3, 0x14402f), (0.62, 0x3fb984), (0.84, 0xf2c14e), (1.0, 0xfff6dc)];
/// Beside and below it, for its frequencies and times
const GUTTER: (f32, f32) = (28.0, 16.0);
/// The frequencies that are marked, and what they're called
const MARKS: [(f32, &str); 8] = [
    (50.0, "50"),
    (100.0, "100"),
    (200.0, "200"),
    (500.0, "500"),
    (1000.0, "1k"),
    (2000.0, "2k"),
    (5000.0, "5k"),
    (10_000.0, "10k"),
];
/// Larger gaps between two frames are no drawing, such as while the window is closed, in seconds
const AWAY: f32 = 0.25;

fn decibels(level: f32) -> f32 {
    20.0 * level.log10()
}
fn rgba(colour: u32, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..rgb(colour) }
}

/// The highest peaks of all strips, inputs first, in the last seconds.
pub struct History {
    /// Rings, whose latest column is at `head`
    columns: Vec<[f32; COLUMNS]>,
    head: usize,
    /// Since that column began, in seconds
    since: f32,
    now: Vec<f32>,
    /// For how many columns nothing was heard
    quiet: Vec<usize>,
}

impl Default for History {
    fn default() -> Self {
        let all = || vec![0.0; STRIPS];
        Self { columns: vec![[0.0; COLUMNS]; STRIPS], head: 0, since: 0.0, now: all(), quiet: vec![COLUMNS; STRIPS] }
    }
}

impl History {
    pub fn add(&mut self, strip: usize, peak: f32) {
        self.now[strip] = self.now[strip].max(peak);
    }
    pub fn forget(&mut self, strip: usize) {
        (self.columns[strip], self.now[strip], self.quiet[strip]) = ([0.0; COLUMNS], 0.0, COLUMNS);
    }
    pub fn advance(&mut self, seconds: f32) {
        let tick = LENGTH / COLUMNS as f32;
        self.since += seconds;
        let ticks = (self.since / tick) as usize;
        self.since -= ticks as f32 * tick;
        for left in (0..ticks.min(COLUMNS)).rev() {
            self.head = (self.head + 1) % COLUMNS;
            for ((ring, now), quiet) in self.columns.iter_mut().zip(&self.now).zip(&mut self.quiet) {
                // nobody looked, so when it was heard isn't known
                let value = if seconds > AWAY && left > 0 { 0.0 } else { *now };
                if value > 0.0 {
                    if (1..=BRIDGE).contains(quiet) {
                        let back = |n: usize| (self.head + COLUMNS - n) % COLUMNS;
                        let level = ring[back(*quiet + 1)].min(value);
                        (1..=*quiet).for_each(|n| ring[back(n)] = level);
                    }
                    *quiet = 0;
                } else {
                    *quiet = (*quiet + 1).min(COLUMNS);
                }
                ring[self.head] = value;
            }
        }
        if ticks > 0 {
            self.now.fill(0.0);
        }
    }
    /// The last so many columns of a strip, oldest first
    fn last(&self, strip: usize, columns: usize) -> Vec<f32> {
        (0..columns).map(|i| self.columns[strip][(self.head + COLUMNS + 1 + i - columns) % COLUMNS]).collect()
    }
}

/// The highest peaks of a strip.
#[derive(Clone, Copy)]
pub struct Highest {
    /// The line on each channel's meter in dB, and since when it's there, in seconds
    lines: [(f32, f32); CHANNELS],
    /// Since it was last clicked, in dB
    peak: f32,
}

impl Default for Highest {
    fn default() -> Self {
        Self { lines: [(Level::MIN_DB, 0.0); CHANNELS], peak: f32::NEG_INFINITY }
    }
}

impl Highest {
    pub fn update(&mut self, peaks: [f32; CHANNELS], seconds: f32, fall: f32) {
        for ((line, since), peak) in self.lines.iter_mut().zip(peaks) {
            let db = decibels(peak).min(Level::MAX_DB);
            *since += seconds;
            if db >= *line {
                (*line, *since) = (db, 0.0);
            } else if *since > STAYS {
                *line = (*line - fall).max(db).max(Level::MIN_DB);
            }
        }
        self.peak = self.peak.max(decibels(peaks.into_iter().fold(0.0, f32::max)));
    }
    pub fn lines(&self) -> [f32; CHANNELS] {
        self.lines.map(|(db, _)| db)
    }
    /// Its text, and whether it reached 0 dB, if anything was heard
    fn told(&self) -> Option<(String, bool)> {
        let full = self.peak >= FULL;
        // without it, what's just below 0 would be -0.0
        let shown = if full { self.peak.max(0.0) } else { self.peak };
        (self.peak > Level::MIN_DB).then(|| (format!("{shown:+.1}"), full))
    }
}

/// Numbers that don't change too quickly to be read.
#[derive(Clone, Default, PartialEq, Debug)]
struct Told {
    peak: Option<(String, bool)>,
    average: Option<f32>,
    /// The loudest frequency
    loudest: Option<f32>,
}

/// All frequencies over the last seconds, with the waveform's columns.
#[derive(Clone)]
struct Past {
    /// For each point of the spectrum, low ones first, a ring whose latest column is at `head`: 255 is 0 dB
    levels: Vec<[u8; COLUMNS]>,
    head: usize,
    /// Since that column began, in seconds
    since: f32,
}

impl Default for Past {
    fn default() -> Self {
        Self { levels: vec![[0; COLUMNS]; PARTS + 1], head: 0, since: 0.0 }
    }
}

impl Past {
    /// Goes on with what's heard now. Whether there's something new to see.
    fn advance(&mut self, now: &[f32], seconds: f32) -> bool {
        let tick = LENGTH / COLUMNS as f32;
        self.since += seconds;
        let ticks = (self.since / tick) as usize;
        self.since -= ticks as f32 * tick;
        for left in (0..ticks.min(COLUMNS)).rev() {
            self.head = (self.head + 1) % COLUMNS;
            // nobody looked, so what was heard isn't known
            let unknown = seconds > AWAY && left > 0;
            for (ring, db) in self.levels.iter_mut().zip(now) {
                ring[self.head] = if unknown { 0 } else { ((1.0 - db / QUIETEST) * 255.0).round() as u8 };
            }
        }
        ticks > 0
    }
    /// The level in dB at a frequency, 0 to 1, and so many seconds ago
    fn level(&self, x: f32, ago: f32) -> f32 {
        let back = ((ago / LENGTH * COLUMNS as f32) as usize).min(COLUMNS - 1);
        let row = ((x * PARTS as f32).round() as usize).min(PARTS);
        let level = self.levels[row][(self.head + COLUMNS - back) % COLUMNS];
        (1.0 - level as f32 / 255.0) * QUIETEST
    }
    /// As a file: it's how GPUI takes a picture. This is the simplest kind, whose rows go upwards, as these do.
    fn bitmap(&self) -> Vec<u8> {
        const HEAD: usize = 54;
        let colours: [[u8; 3]; 256] = std::array::from_fn(|i| {
            let Rgba { r, g, b, .. } = colour(i as f32 / 255.0);
            [b, g, r].map(|part| (part * 255.0).round() as u8)
        });
        // each row fills whole words
        let row = (COLUMNS * 3).next_multiple_of(4);
        let all = HEAD + row * (PARTS + 1);
        let mut file = Vec::with_capacity(all);
        file.extend(b"BM");
        [all as u32, 0, HEAD as u32, 40, COLUMNS as u32, PARTS as u32 + 1]
            .iter()
            .for_each(|n| file.extend(n.to_le_bytes()));
        // one plane of 24 bits, not compressed
        [1u16, 24].iter().for_each(|n| file.extend(n.to_le_bytes()));
        file.resize(HEAD, 0);
        for (i, ring) in self.levels.iter().enumerate() {
            let (new, old) = ring.split_at(self.head + 1);
            old.iter().chain(new).for_each(|level| file.extend(colours[*level as usize]));
            file.resize(HEAD + row * (i + 1), 0);
        }
        file
    }
}

/// Of a level in the spectrogram, 0 to 1
fn colour(level: f32) -> Rgba {
    let above = COLOURS.iter().position(|(at, _)| *at >= level).unwrap_or(COLOURS.len() - 1).max(1);
    let [(low, from), (high, to)] = [COLOURS[above - 1], COLOURS[above]].map(|(at, colour)| (at, rgb(colour)));
    let part = (level - low) / (high - low);
    let mix = |from: f32, to: f32| from + (to - from) * part;
    Rgba { r: mix(from.r, to.r), g: mix(from.g, to.g), b: mix(from.b, to.b), a: 1.0 }
}

/// What the analyzer shows.
#[derive(Clone)]
struct View {
    /// The line and the highest it was, in dB, evenly over the octaves
    shown: Vec<f32>,
    highest: Vec<f32>,
    loudest: Option<f32>,
    told: Told,
    past: Past,
}

impl Default for View {
    fn default() -> Self {
        let quiet = || vec![QUIETEST; PARTS + 1];
        Self { shown: quiet(), highest: quiet(), loudest: None, told: Told::default(), past: Past::default() }
    }
}

/// Where the mouse is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Pointer {
    /// The frequency, 0 to 1
    x: f32,
    /// Over the spectrogram, how many seconds ago that was
    ago: Option<f32>,
}

/// The frequencies of the strip whose options are open.
pub struct Spectrum {
    watched: Option<(Strip, Spot)>,
    fft: Option<Arc<dyn RealToComplex<f32>>>,
    window: Vec<f32>,
    frames: Vec<Frame>,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    /// Of each of the transform's frequencies, 1 being a tone at full scale
    powers: Vec<f32>,
    /// Heard now, in dB, evenly over the octaves
    heard: Vec<f32>,
    view: View,
    written: u64,
    /// For how long nothing arrived, in seconds
    still: f32,
    average: f32,
    told_since: f32,
    /// All as it was when the picture was stopped, with the waveform
    frozen: Option<Box<(View, Vec<f32>)>>,
    pointer: Option<Pointer>,
    /// The spectrogram, and whether it's not the latest
    picture: Option<Arc<RenderImage>>,
    is_old: bool,
}

impl Default for Spectrum {
    fn default() -> Self {
        Self {
            watched: None,
            fft: None,
            window: vec![],
            frames: vec![],
            input: vec![],
            output: vec![],
            powers: vec![],
            heard: vec![QUIETEST; PARTS + 1],
            view: View::default(),
            written: 0,
            still: 0.0,
            average: 0.0,
            told_since: f32::INFINITY,
            frozen: None,
            pointer: None,
            picture: None,
            is_old: true,
        }
    }
}

impl Spectrum {
    /// Goes on with the latest sound, of whatever the open panel is about.
    pub fn update(&mut self, controls: &Controls, open: Option<List>, rate: u32, time: Duration, fall: f32) {
        let watched = match open {
            Some(List::Effects(strip)) => Some((strip, Spot::Equalizer)),
            Some(List::Analyzer(strip)) => Some((strip, Spot::Level)),
            _ => None,
        };
        if watched != self.watched {
            controls.scope.watch(watched.map(|(strip, spot)| (strip.place(), spot)));
            // what's needed for the calculation stays, and the picture until there's another one
            let old = std::mem::take(self);
            let Spectrum { fft, window, frames, input, output, powers, picture, .. } = old;
            *self = Self { watched, fft, window, frames, input, output, powers, picture, ..Self::default() };
        }
        if watched.is_none() {
            return;
        }
        let seconds = time.as_secs_f32();
        self.prepare(rate);
        let written = controls.scope.latest(&mut self.frames);
        self.still = if written == self.written { self.still + seconds } else { 0.0 };
        if self.still > AWAY {
            self.powers.fill(0.0);
            self.frames.fill([0.0; 2]);
        } else if written != self.written {
            self.transform();
        }
        self.written = written;
        self.draw(rate, fall);
        if let Some((_, Spot::Level)) = watched
            && self.view.past.advance(&self.heard, seconds)
        {
            self.is_old |= self.frozen.is_none();
        }
        let sum = self.frames.iter().fold([0.0; 2], |s, f| [s[0] + f[0] * f[0], s[1] + f[1] * f[1]]);
        let power = sum[0].max(sum[1]) / self.frames.len() as f32;
        self.average += (power - self.average) * (1.0 - (-seconds).exp());
        self.told_since += seconds;
    }

    /// For sound at this rate. A long window tells low notes apart, a short one follows quickly: this is about 0.17 s.
    fn prepare(&mut self, rate: u32) {
        let size = (rate as usize * 3 / 20).next_power_of_two();
        if self.window.len() == size {
            return;
        }
        let fft = RealFftPlanner::new().plan_fft_forward(size);
        (self.input, self.output) = (fft.make_input_vec(), fft.make_output_vec());
        self.powers = vec![0.0; self.output.len()];
        self.fft = Some(fft);
        self.frames = vec![[0.0; 2]; size];
        // Hann's
        let turn = std::f32::consts::TAU / size as f32;
        self.window = (0..size).map(|i| 0.5 - 0.5 * (turn * i as f32).cos()).collect();
    }

    /// Each side for itself, and the louder one counts: together, opposite ones would be silent.
    fn transform(&mut self) {
        let Some(fft) = &self.fft else { return };
        // half of a tone is at the negative frequencies, and the window takes half of the rest
        let whole = 4.0 / self.window.len() as f32;
        self.powers.fill(0.0);
        for side in 0..2 {
            for ((to, frame), weight) in self.input.iter_mut().zip(&self.frames).zip(&self.window) {
                *to = frame[side] * weight;
            }
            if fft.process(&mut self.input, &mut self.output).is_err() {
                return;
            }
            for (power, x) in self.powers.iter_mut().zip(&self.output) {
                *power = power.max(x.norm_sqr() * whole * whole);
            }
        }
    }

    fn draw(&mut self, rate: u32, fall: f32) {
        let bin = rate as f32 / self.window.len() as f32;
        let last = self.powers.len() - 1;
        let db = |i: usize| 10.0 * self.powers[i.min(last)].max(1e-12).log10();
        // to the middle between two points
        let half = frequency(0.5 / PARTS as f32) / frequency(0.0);
        let lines = self.view.shown.iter_mut().zip(&mut self.view.highest).zip(&mut self.heard);
        for (i, ((shown, highest), heard)) in lines.enumerate() {
            let at = frequency(i as f32 / PARTS as f32) / bin;
            let (low, high) = ((at / half).ceil() as usize, (at * half).floor() as usize);
            let level = if high > low {
                (low..=high).map(db).fold(f32::MIN, f32::max)
            } else {
                let (first, part) = (at.floor(), at.fract());
                db(first as usize) * (1.0 - part) + db(first as usize + 1) * part
            };
            *heard = level.clamp(QUIETEST, 0.0);
            *shown = level.max(*shown - fall).clamp(QUIETEST, 0.0);
            *highest = highest.max(*shown);
        }
        let (from, to) = ((20.0 / bin) as usize, ((20_000.0 / bin) as usize).min(last - 1));
        let top = (from.max(1)..=to).max_by(|a, b| self.powers[*a].total_cmp(&self.powers[*b]));
        self.view.loudest = top.filter(|top| db(*top) > QUIETEST).map(|top| {
            // between two of them, where a parabola through the three highest has its top
            let [a, b, c] = [db(top - 1), db(top), db(top + 1)];
            let aside = if a + c < 2.0 * b { (a - c) / (2.0 * (a - 2.0 * b + c)) } else { 0.0 };
            (top as f32 + aside) * bin
        });
    }

    /// What the numbers say. They change four times a second.
    pub fn tell(&mut self, highest: &Highest) {
        if self.told_since > 0.25 {
            let average = Some(10.0 * self.average.log10()).filter(|db| *db > QUIETEST);
            self.view.told = Told { peak: highest.told(), average, loudest: self.view.loudest };
            self.told_since = 0.0;
        }
    }

    /// What's to be seen: how it is, or was when it was stopped
    fn view(&self) -> &View {
        self.frozen.as_ref().map_or(&self.view, |f| &f.0)
    }
    /// Stops the pictures, or goes on. The calculation always does, so that nothing is missing afterwards.
    fn freeze(&mut self, wave: impl FnOnce() -> Vec<f32>) {
        self.frozen = if self.frozen.is_some() { None } else { Some(Box::new((self.view.clone(), wave()))) };
        self.is_old = true;
    }
    /// Makes the spectrogram's picture, if there's something new.
    pub fn paint_past(&mut self, window: &mut Window, cx: &App) {
        if !std::mem::take(&mut self.is_old) {
            return;
        }
        let file = Image::from_bytes(ImageFormat::Bmp, self.view().past.bitmap());
        let picture = file.to_image_data(cx.svg_renderer()).ok();
        if let Some(old) = std::mem::replace(&mut self.picture, picture) {
            let _ = window.drop_image(old);
        }
    }

    #[cfg(test)]
    pub fn loudest(&self) -> Option<f32> {
        self.view().loudest
    }
    #[cfg(test)]
    pub fn pointer(&self) -> Option<(f32, Option<f32>)> {
        self.pointer.map(|p| (p.x, p.ago))
    }
    /// The loudest frequency so many seconds ago, 0 to 1, and its level in dB
    #[cfg(test)]
    pub fn past(&self, ago: f32) -> (f32, f32) {
        let all = (0..=PARTS).map(|i| i as f32 / PARTS as f32).map(|x| (x, self.view().past.level(x, ago)));
        all.max_by(|a, b| a.1.total_cmp(&b.1)).unwrap()
    }

    /// The level at a place on the line, 0 to 1
    fn level(&self, x: f32) -> f32 {
        self.view().shown[((x * PARTS as f32).round() as usize).min(PARTS)]
    }

    pub fn shape(&self) -> Vec<f32> {
        heights(&self.view().shown)
    }

    /// Something to look at without sound
    #[cfg(feature = "pictures")]
    pub fn pretend(&mut self) {
        let hill = |x: f32, at: f32, wide: f32| (-((x - at) / wide).powi(2)).exp();
        for i in 0..=PARTS {
            let x = i as f32 / PARTS as f32;
            let rough = ((i * 7919 % 101) as f32 / 101.0 - 0.5) * 7.0;
            let smooth = -62.0 + 42.0 * hill(x, 0.23, 0.13) + 24.0 * hill(x, 0.5, 0.17) + 14.0 * hill(x, 0.75, 0.1);
            self.view.shown[i] = (smooth + rough).max(QUIETEST);
            self.view.highest[i] = smooth + 6.0;
        }
        // a melody over a beat
        self.view.past = Past::default();
        for column in 0..COLUMNS {
            let seconds = column as f32 / COLUMNS as f32 * LENGTH;
            let beat = (-5.0 * (seconds * 2.0).fract()).exp();
            let note = [0.42, 0.46, 0.49, 0.44, 0.52, 0.47, 0.42][(seconds / LENGTH * 7.0) as usize];
            let held = (seconds / LENGTH * 7.0).fract();
            let now: Vec<f32> = (0..=PARTS)
                .map(|i| {
                    let x = i as f32 / PARTS as f32;
                    let rough = ((i * 7919 + column * 104_729) % 101) as f32 / 101.0 * 8.0;
                    let tones =
                        (0..4).map(|n| (58.0 - 9.0 * n as f32 - 14.0 * held) * hill(x, note + 0.09 * n as f32, 0.008));
                    let sounds = [(30.0 + 18.0 * beat) * hill(x, 0.24, 0.09), 26.0 * beat * hill(x, 0.95, 0.2)];
                    let loud = tones.chain(sounds).fold(12.0 * hill(x, 0.4, 0.4), f32::max);
                    (QUIETEST + loud + rough).clamp(QUIETEST, 0.0)
                })
                .collect();
            self.view.past.advance(&now, LENGTH / COLUMNS as f32 * 1.0001);
        }
        self.is_old = true;
        self.view.told = Told { peak: Some(("-9.4".into(), false)), average: Some(-21.3), loudest: Some(105.0) };
        (self.told_since, self.pointer) = (0.0, Some(Pointer { x: 0.62, ago: Some(3.2) }));
    }
}

#[cfg(feature = "pictures")]
impl History {
    pub fn pretend(&mut self) {
        for (n, ring) in self.columns.iter_mut().enumerate() {
            for (i, level) in ring.iter_mut().enumerate() {
                let beat = (i as f32 / (24 + n % 5 * 7) as f32).fract();
                *level = 0.4 * (-3.0 * beat).exp() + 0.04 + (i * 31 % 17) as f32 / 400.0;
            }
            if n == 1 {
                ring[(self.head + COLUMNS - 40) % COLUMNS] = 1.1;
            }
        }
    }
}
#[cfg(feature = "pictures")]
impl Highest {
    pub fn pretend(&mut self, shown: [f32; CHANNELS], peak: f32) {
        (self.lines, self.peak) = (shown.map(|db| ((db + 7.0).min(peak), 0.0)), peak);
    }
}

/// Where levels are in a picture of the frequencies, 0 to 1
fn heights(levels: &[f32]) -> Vec<f32> {
    levels.iter().map(|db| 1.0 - db / QUIETEST).collect()
}

/// Fills what's between a line and a level. Both have heights from 0 to 1, evenly from left to right.
pub fn paint_area(bounds: Bounds<Pixels>, line: &[f32], level: f32, colour: Rgba, window: &mut Window) {
    let at = |x: f32, y: f32| bounds.origin + point(bounds.size.width * x, bounds.size.height * (1.0 - y));
    let last = (line.len() - 1) as f32;
    let mut path = PathBuilder::fill();
    path.move_to(at(0.0, level));
    line.iter().enumerate().for_each(|(i, y)| path.line_to(at(i as f32 / last, y.clamp(-0.1, 1.1))));
    path.line_to(at(1.0, level));
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, colour);
    }
}
pub fn paint_line(bounds: Bounds<Pixels>, line: &[f32], width: f32, colour: Rgba, window: &mut Window) {
    let last = (line.len() - 1) as f32;
    let mut path = PathBuilder::stroke(px(width));
    for (i, y) in line.iter().enumerate() {
        let y = 1.0 - y.clamp(-0.1, 1.1);
        let at = bounds.origin + point(bounds.size.width * (i as f32 / last), bounds.size.height * y);
        if i == 0 { path.move_to(at) } else { path.line_to(at) }
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, colour);
    }
}

/// Columns around the middle. Quiet sound is drawn larger than it is, or it couldn't be seen.
fn waveform(columns: Vec<f32>) -> impl IntoElement {
    let draw = move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut gpui::App| {
        let width = bounds.size.width / columns.len() as f32;
        let full = 10f32.powf(FULL / 20.0);
        for (i, peak) in columns.iter().enumerate() {
            let (height, colour) = match *peak {
                peak if peak >= full => (1.0, METER[2]),
                peak => (peak.sqrt() * 0.9, SECONDARY),
            };
            let height = (bounds.size.height * height).max(px(1.));
            let at = bounds.origin + point(width * i as f32, (bounds.size.height - height) / 2.0);
            window.paint_quad(fill(Bounds::new(at, size(width, height)), rgb(colour)));
        }
    };
    canvas(|_, _, _| (), draw).size_full()
}

impl Mixer {
    /// The last seconds of a strip. A click opens the analyzer.
    pub fn wave(&self, strip: Strip, name: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let key = fader(strip).key();
        let open = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_options(List::Analyzer(strip), window, cx)
        };
        let columns = self.history.last(strip.place(), (STRIP_WIDTH - 20.0) as usize);
        self.pressable(format!("wave-{key}"), Role::Button, format!("{name}: analyzer"), open, cx)
            .flex_none()
            .h(px(22.))
            .rounded(px(4.))
            .overflow_hidden()
            .bg(rgb(WINDOW))
            .hover(|s| s.bg(rgb(BUTTON)))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .child(waveform(columns))
    }

    /// The highest peak of a strip, until it's clicked
    pub fn peak(&self, strip: Strip, name: &str, cx: &mut Context<Self>) -> Option<Stateful<gpui::Div>> {
        let (text, full) = self.highest[strip.place()].told()?;
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.highest[strip.place()] = Highest::default();
            cx.notify();
        };
        let label = format!("{name}: highest peak {text} dB, forget it");
        let peak = self
            .pressable(format!("peak-{}", fader(strip).key()), Role::Button, label, press, cx)
            .flex_none()
            // more room to click than the line has
            .h(px(18.))
            .my(px(-2.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .text_color(rgb(SECONDARY))
            .child(format!("Peak {text}"));
        Some(if full { peak.px(px(5.)).bg(rgb(MUTED.0)).text_color(rgb(MUTED.1)) } else { peak })
    }

    /// The tab, and what's beside its name
    pub fn analyzer_panel(&self, strip: Strip, cx: &mut Context<Self>) -> (Option<AnyElement>, AnyElement) {
        let frozen = self.spectrum.frozen.is_some();
        let freeze = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            let history = &this.history;
            this.spectrum.freeze(|| history.last(strip.place(), COLUMNS));
            cx.notify();
        };
        let freeze = self
            .pressable("analyzer-freeze".into(), Role::Switch, "Freeze".into(), freeze, cx)
            .aria_toggled(if frozen { Toggled::True } else { Toggled::False });
        let freeze =
            link(freeze).when(frozen, |b| b.text_color(rgb(TEXT))).child(if frozen { "Go on" } else { "Freeze" });
        let told = &self.spectrum.view().told;
        let none = || "-".to_owned();
        let numbers = [
            ("Peak", told.peak.as_ref().map_or_else(none, |(text, _)| format!("{text} dB"))),
            ("Average level", told.average.map_or_else(none, |db| format!("{db:.1} dB"))),
            ("Loudest at", told.loudest.map_or_else(none, hertz)),
        ];
        let full = told.peak.as_ref().is_some_and(|(_, full)| *full);
        let numbers = numbers.into_iter().enumerate().map(|(i, (what, value))| {
            let value =
                div().text_size(px(13.)).text_color(rgb(if full && i == 0 { PROBLEM } else { TEXT })).child(value);
            div().flex().flex_col().gap(px(1.)).child(div().text_color(rgb(SECONDARY)).child(what)).child(value)
        });
        let numbers = div().flex_none().w(px(92.)).flex().flex_col().gap(px(16.)).text_size(px(11.)).children(numbers);
        let columns = match &self.spectrum.frozen {
            Some(frozen) => frozen.1.clone(),
            None => self.history.last(strip.place(), COLUMNS),
        };
        // in a higher window it gets some of the room
        let more = (f32::from(self.options_size.height) - OPTIONS.1).max(0.0) * 0.13;
        let wave = div().flex_none().h(px(48.0 + more)).rounded(px(6.)).overflow_hidden().bg(rgb(TRACK));
        let times = div()
            .flex_none()
            .h(px(16.))
            .flex()
            .justify_between()
            .mt(px(-5.))
            .text_size(px(11.))
            .text_color(rgb(SECONDARY))
            .child(format!("{LENGTH:.0} seconds ago"))
            .child(if frozen { "When it was frozen" } else { "Now" });
        let pictures = div()
            .flex_1()
            .min_h_0()
            .flex()
            .gap(px(20.))
            .child(self.frequencies(cx))
            .child(self.spectrogram(cx))
            .child(numbers.child(scale()));
        let panel = div()
            .id("analyzer")
            .size_full()
            .px(px(EDGE))
            .pb(px(20.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(pictures)
            .child(wave.child(waveform(columns)))
            .child(times);
        (Some(freeze.into_any_element()), panel.into_any_element())
    }

    fn frequencies(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (shown, highest) = (self.spectrum.shape(), heights(&self.spectrum.view().highest));
        let point = self.follow_pointer(false, cx);
        let draw = move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
            paint_area(bounds, &shown, 0.0, rgba(METER[0], 0.35), window);
            paint_line(bounds, &highest, 1.0, rgb(SECONDARY), window);
            paint_line(bounds, &shown, 1.5, rgb(METER[0]), window);
            point(bounds, window);
        };
        let levels = [(-20.0, true), (-40.0, true), (-60.0, false)].map(|(db, named)| {
            let text = div().pl(px(4.)).pt(px(2.)).text_size(px(9.)).text_color(rgb(SECONDARY));
            let y = relative(db / QUIETEST);
            div()
                .absolute()
                .top(y)
                .w_full()
                .border_t_1()
                .border_color(rgb(BUTTON))
                .children(named.then(|| text.child(format!("{db:.0}"))))
        });
        let marks = MARKS.map(|(hz, text)| {
            div()
                .absolute()
                .top_0()
                .h_full()
                .left(relative(across(hz)))
                .border_l_1()
                // each tenfold stands out a little
                .border_color(rgb(if is_main(hz) { BUTTON } else { STRIP }))
                .pl(px(3.))
                .flex()
                .items_end()
                .text_size(px(9.))
                .text_color(rgb(SECONDARY))
                .child(text)
        });
        let under = self.spectrum.pointer.map(|Pointer { x, .. }| {
            let tip = tip(x, self.spectrum.level(x), None).top(px(10.));
            // on the side where there's room
            let tip = if x < 0.7 { tip.left(px(8.)) } else { tip.right(px(8.)) };
            div().absolute().bg(rgb(TEXT)).top_0().h_full().w(px(1.)).left(relative(x)).child(tip)
        });
        picture()
            .debug_selector(|| "analyzer-frequencies".into())
            .children(marks)
            .children(levels)
            .child(canvas(|_, _, _| (), draw).absolute().size_full())
            .children(under)
    }

    /// The last seconds: low notes at the bottom, and now at the right
    fn spectrogram(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (past, point) = (self.spectrum.picture.clone(), self.follow_pointer(true, cx));
        let draw = move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
            if let Some(past) = &past {
                let _ = window.paint_image(bounds, bounds, Corners::default(), past.clone(), 0, false);
            }
            point(bounds, window);
        };
        let small =
            || div().absolute().text_size(px(9.)).line_height(px(12.)).whitespace_nowrap().text_color(rgb(SECONDARY));
        let marks = MARKS.map(|(hz, text)| {
            let main = is_main(hz);
            let long = if main { 4.0 } else { 2.0 };
            let tick = div().absolute().top_0().left(px(GUTTER.0 - long)).w(px(long)).h(px(1.)).bg(rgb(0x5b606b));
            div()
                .absolute()
                .left_0()
                .top(relative(1.0 - across(hz)))
                .children(main.then(|| small().left(px(5.)).top(px(-6.)).child(text)))
                .child(tick)
        });
        let times = div()
            .absolute()
            .left(px(GUTTER.0))
            .right_0()
            .bottom_0()
            .h(px(GUTTER.1))
            .child(small().left(px(2.)).top(px(2.)).child(format!("{LENGTH:.0} s ago")))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(small().relative().top(px(2.)).child(format!("{:.0} s", LENGTH / 2.0))),
            )
            .child(small().right(px(5.)).top(px(2.)).child("Now"));
        let pointed = self.spectrum.pointer.map(|Pointer { x, ago }| {
            let line = || div().absolute().bg(rgb(TEXT));
            let across = line().left_0().w_full().h(px(1.)).top(relative(1.0 - x));
            let up = ago.map(|ago| {
                let tip = tip(x, self.spectrum.view().past.level(x, ago), Some(ago));
                // over the line, or under it at the top, and on the side where there's room
                let tip = if x < 0.8 { tip.top(px(-28.)) } else { tip.top(px(8.)) };
                let tip = if ago < LENGTH / 2.0 { tip.right(px(8.)) } else { tip.left(px(8.)) };
                let corner = div().absolute().left(relative(1.0 - ago / LENGTH)).top(relative(1.0 - x));
                let up = line().top_0().h_full().w(px(1.)).left(relative(1.0 - ago / LENGTH));
                div().absolute().top_0().left_0().size_full().child(up).child(corner.child(tip))
            });
            div().absolute().top_0().left_0().size_full().child(across).children(up)
        });
        let inside = || div().absolute().top_0().left(px(GUTTER.0)).right_0().bottom(px(GUTTER.1));
        picture()
            .child(
                inside()
                    .debug_selector(|| "analyzer-spectrogram".into())
                    .child(canvas(|_, _, _| (), draw).absolute().size_full())
                    .children(pointed),
            )
            .child(div().absolute().top_0().left_0().w(px(GUTTER.0)).bottom(px(GUTTER.1)).children(marks))
            .child(times)
    }

    /// Follows the mouse over one of the two pictures. Each leaves the other's alone.
    fn follow_pointer(&self, past: bool, cx: &mut Context<Self>) -> impl Fn(Bounds<Pixels>, &mut Window) + 'static {
        let mixer = cx.entity().downgrade();
        move |bounds, window| {
            let set = {
                let mixer = mixer.clone();
                move |pointer: Option<Pointer>, cx: &mut App| {
                    let _ = mixer.update(cx, |this, _| {
                        let now = &mut this.spectrum.pointer;
                        if pointer.is_some() || now.is_some_and(|p| p.ago.is_some() == past) {
                            *now = pointer;
                        }
                    });
                }
            };
            let left = set.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    let x = (e.position.x - bounds.left()) / bounds.size.width;
                    let y = (e.position.y - bounds.top()) / bounds.size.height;
                    let there = if past {
                        Pointer { x: 1.0 - y, ago: Some((1.0 - x) * LENGTH) }
                    } else {
                        Pointer { x, ago: None }
                    };
                    set(bounds.contains(&e.position).then_some(there), cx);
                }
            });
            window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    left(None, cx);
                }
            });
        }
    }
}

fn is_main(hz: f32) -> bool {
    hz == 100.0 || hz == 1000.0 || hz == 10_000.0
}

/// The frame of a picture
fn picture() -> Div {
    div().relative().flex_1().min_w_0().h_full().rounded(px(6.)).overflow_hidden().bg(rgb(TRACK))
}

/// What's under the mouse
fn tip(x: f32, level: f32, ago: Option<f32>) -> Div {
    let quiet = if level <= QUIETEST { "below " } else { "" };
    let ago = ago.map_or(String::new(), |ago| format!("   {ago:.1} s ago"));
    div()
        .absolute()
        .h(px(20.))
        .px(px(8.))
        .flex()
        .items_center()
        .whitespace_nowrap()
        .rounded(px(4.))
        .bg(rgb(HIGHLIGHT))
        .text_size(px(11.))
        .child(format!("{}   {quiet}{level:.0} dB{ago}", hertz(frequency(x))))
}

/// What the spectrogram's colours mean
fn scale() -> impl IntoElement {
    let parts = COLOURS.windows(2).map(|pair| {
        let [(low, from), (high, to)] = [pair[0], pair[1]];
        let part = div().h_full().w(relative(high - low));
        part.bg(linear_gradient(90., linear_color_stop(rgb(from), 0.), linear_color_stop(rgb(to), 1.)))
    });
    let ends = div().flex().justify_between().text_size(px(9.)).line_height(px(12.)).text_color(rgb(SECONDARY));
    div()
        .mt(px(11.))
        .flex()
        .flex_col()
        .gap(px(5.))
        .child(div().w_full().h(px(6.)).rounded(px(3.)).overflow_hidden().flex().children(parts))
        .child(ends.child(format!("{QUIETEST:.0} dB")).child("0 dB"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: f32 = LENGTH / COLUMNS as f32;

    #[test]
    fn the_waveform_moves_with_time() {
        let mut history = History::default();
        history.add(0, 0.5);
        history.add(0, 0.2);
        history.advance(TICK * 1.01);
        history.add(0, 0.3);
        history.advance(TICK * 0.5);
        assert_eq!(history.last(0, 2), [0.0, 0.5], "that column isn't over yet");
        history.add(0, 0.1);
        history.advance(TICK * 0.5);
        assert_eq!((history.last(0, 3), history.last(1, 1)), (vec![0.0, 0.5, 0.3], vec![0.0]));
        // after the window was closed, only what's heard now is known
        history.add(0, 0.9);
        history.advance(60.0);
        let all = history.last(0, COLUMNS);
        assert!(all[..COLUMNS - 1].iter().all(|p| *p == 0.0) && all[COLUMNS - 1] == 0.9);
        history.forget(0);
        assert!(history.last(0, COLUMNS).iter().all(|p| *p == 0.0));
    }

    #[test]
    fn large_buffers_leave_no_gaps_in_the_waveform() {
        let mut history = History::default();
        // 4096 samples at 48 kHz are four columns
        for i in 0..12 {
            if i % 4 == 0 {
                history.add(0, if i < 8 { 0.5 } else { 0.25 });
            }
            history.advance(TICK * 1.001);
        }
        assert_eq!(history.last(0, 12)[..9], [0.5, 0.5, 0.5, 0.5, 0.5, 0.25, 0.25, 0.25, 0.25]);
        // silence is silent
        (0..20).for_each(|_| history.advance(TICK * 1.001));
        history.add(0, 0.5);
        history.advance(TICK * 1.001);
        assert_eq!(history.last(0, 11)[..], [&[0.0; 10][..], &[0.5]].concat());
    }

    #[test]
    fn the_highest_peak_stays() {
        let mut highest = Highest::default();
        assert_eq!(highest.told(), None);
        let peaks = |peak: f32| std::array::from_fn(|c| if c == 0 { peak } else { 0.0 });
        highest.update(peaks(0.5), 0.1, 2.6);
        for _ in 0..14 {
            highest.update(peaks(0.1), 0.1, 2.6);
        }
        assert!((highest.lines()[0] + 6.02).abs() < 0.01 && highest.lines()[1] == Level::MIN_DB);
        (0..3).for_each(|_| highest.update(peaks(0.1), 0.1, 2.6));
        assert!(highest.lines()[0] < -8.0, "it falls after a moment");
        (0..20).for_each(|_| highest.update(peaks(0.1), 0.1, 2.6));
        assert!((highest.lines()[0] + 20.0).abs() < 0.01, "to where the sound is");
        assert_eq!(highest.told(), Some(("-6.0".into(), false)));
        for (peak, told) in [(0.99, ("-0.1", false)), (0.997, ("+0.0", true)), (1.2, ("+1.6", true))] {
            highest.update(peaks(peak), 0.1, 2.6);
            assert_eq!(highest.told(), Some((told.0.into(), told.1)));
        }
    }

    #[test]
    fn tones_are_where_they_should_be() {
        for rate in [44_100, 48_000, 96_000, 192_000] {
            for (hz, level, sides) in [
                (50.0, 0.5, [1.0, 1.0]),
                (440.0, 1.0, [0.0, 1.0]),
                (1000.0, 0.1, [1.0, -1.0]),
                (12_345.0, 0.5, [1.0, 0.0]),
            ] {
                let mut s = Spectrum::default();
                s.prepare(rate);
                let turn = std::f64::consts::TAU * hz / rate as f64;
                for (i, frame) in s.frames.iter_mut().enumerate() {
                    *frame = sides.map(|side: f32| side * level * (turn * i as f64).sin() as f32);
                }
                s.transform();
                s.draw(rate, 0.0);
                let found = s.view.loudest.unwrap() as f64;
                assert!((found / hz - 1.0).abs() < 0.01, "{hz} Hz at {rate}: {found}");
                let (wanted, top) = (decibels(level), s.view.shown.iter().copied().fold(QUIETEST, f32::max));
                // Hann's window shows a tone between two of its frequencies up to 1.4 dB too quiet
                assert!((-1.6..0.1).contains(&(top - wanted)), "{hz} Hz at {rate}: {top} instead of {wanted}");
                let at = s.level(across(hz as f32));
                assert!((at - top).abs() < 1.5, "{hz} Hz at {rate}: {at} there, {top} at most");
                // three octaves away it's silent
                assert!(s.level(across(hz as f32 / 8.0).max(0.0)) < wanted - 50.0 || hz < 100.0);
            }
        }
    }

    #[test]
    fn the_spectrogram_keeps_the_last_seconds() {
        let mut past = Past::default();
        let mut now = vec![QUIETEST; PARTS + 1];
        now[PARTS] = 0.0;
        assert!(!past.advance(&now, TICK * 0.5) && past.advance(&now, TICK * 0.6));
        now[PARTS] = QUIETEST;
        now[0] = -40.0;
        past.advance(&now, TICK);
        assert_eq!((past.level(1.0, 0.0), past.level(1.0, TICK * 1.5)), (QUIETEST, 0.0));
        assert!((past.level(0.0, 0.0) + 40.0).abs() < 0.2);
        // the picture has the latest at the right, and high notes at the top, which is its end
        let file = past.bitmap();
        let row = COLUMNS * 3;
        assert_eq!(file.len(), 54 + row * (PARTS + 1));
        let at = |x: usize, y: usize| &file[54 + y * row + x * 3..][..3];
        assert_eq!(at(COLUMNS - 2, PARTS), [0xdc, 0xf6, 0xff]);
        assert_eq!(at(COLUMNS - 1, PARTS), [0x12, 0x10, 0x0f]);
        assert_ne!(at(COLUMNS - 1, 0), at(COLUMNS - 2, 0));
        // what was missed isn't known
        past.advance(&now, 3.0);
        assert_eq!((past.level(0.0, 1.0), past.level(1.0, 1.0)), (QUIETEST, QUIETEST));
    }
}

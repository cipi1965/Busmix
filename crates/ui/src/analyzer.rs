//! How a strip's sound looks: the waveform and the highest peaks on each strip, its frequencies behind the equalizer,
//! and the tab with all of that, from the design (FigCraft, "Meters and analyzer").

use crate::effects::{CROSS, across, frequency, hertz};
use crate::look::*;
use crate::mixer::{List, Mixer};
use crate::options::fader;
use crate::strips::icon;
use busmix_io::Strip;
use busmix_io::engine::{CHANNELS, Controls, Frame, Level, STRIPS, Spot};
use gpui::{
    AnyElement, Bounds, Context, DispatchPhase, FocusHandle, IntoElement, MouseMoveEvent, PathBuilder, Pixels, Rgba,
    Role, Stateful, Toggled, Window, anchored, canvas, deferred, div, fill, point, prelude::*, px, relative, rgb, size,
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

/// The frequencies of the strip whose panel is open.
pub struct Spectrum {
    watched: Option<(Strip, Spot)>,
    fft: Option<Arc<dyn RealToComplex<f32>>>,
    window: Vec<f32>,
    frames: Vec<Frame>,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    /// Of each of the transform's frequencies, 1 being a tone at full scale
    powers: Vec<f32>,
    /// The line and the highest it was, in dB, evenly over the octaves
    shown: Vec<f32>,
    highest: Vec<f32>,
    written: u64,
    /// For how long nothing arrived, in seconds
    still: f32,
    average: f32,
    loudest: Option<f32>,
    told: Told,
    told_since: f32,
    /// The waveform as it was when the picture was stopped
    frozen: Option<Vec<f32>>,
    /// Where the mouse is over the frequencies, 0 to 1
    pointer: Option<f32>,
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
            shown: vec![QUIETEST; PARTS + 1],
            highest: vec![QUIETEST; PARTS + 1],
            written: 0,
            still: 0.0,
            average: 0.0,
            loudest: None,
            told: Told::default(),
            told_since: f32::INFINITY,
            frozen: None,
            pointer: None,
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
            // what's needed for the calculation stays
            let old = std::mem::take(self);
            let Spectrum { fft, window, frames, input, output, powers, .. } = old;
            *self = Self { watched, fft, window, frames, input, output, powers, ..Self::default() };
        }
        if watched.is_none() || self.frozen.is_some() {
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
        for (i, (shown, highest)) in self.shown.iter_mut().zip(&mut self.highest).enumerate() {
            let at = frequency(i as f32 / PARTS as f32) / bin;
            let (low, high) = ((at / half).ceil() as usize, (at * half).floor() as usize);
            let level = if high > low {
                (low..=high).map(db).fold(f32::MIN, f32::max)
            } else {
                let (first, part) = (at.floor(), at.fract());
                db(first as usize) * (1.0 - part) + db(first as usize + 1) * part
            };
            *shown = level.max(*shown - fall).clamp(QUIETEST, 0.0);
            *highest = highest.max(*shown);
        }
        let (from, to) = ((20.0 / bin) as usize, ((20_000.0 / bin) as usize).min(last - 1));
        let top = (from.max(1)..=to).max_by(|a, b| self.powers[*a].total_cmp(&self.powers[*b]));
        self.loudest = top.filter(|top| db(*top) > QUIETEST).map(|top| {
            // between two of them, where a parabola through the three highest has its top
            let [a, b, c] = [db(top - 1), db(top), db(top + 1)];
            let aside = if a + c < 2.0 * b { (a - c) / (2.0 * (a - 2.0 * b + c)) } else { 0.0 };
            (top as f32 + aside) * bin
        });
    }

    /// What the numbers say. They change four times a second.
    pub fn tell(&mut self, highest: &Highest) {
        if self.frozen.is_none() && self.told_since > 0.25 {
            let average = Some(10.0 * self.average.log10()).filter(|db| *db > QUIETEST);
            self.told = Told { peak: highest.told(), average, loudest: self.loudest };
            self.told_since = 0.0;
        }
    }

    #[cfg(test)]
    pub fn loudest(&self) -> Option<f32> {
        self.loudest
    }
    #[cfg(test)]
    pub fn pointer(&self) -> Option<f32> {
        self.pointer
    }

    /// The level at a place on the picture, 0 to 1
    fn level(&self, x: f32) -> f32 {
        self.shown[((x * PARTS as f32).round() as usize).min(PARTS)]
    }

    pub fn shape(&self) -> Vec<f32> {
        heights(&self.shown)
    }

    /// Something to look at without sound
    #[cfg(feature = "pictures")]
    pub fn pretend(&mut self) {
        let hill = |x: f32, at: f32, wide: f32| (-((x - at) / wide).powi(2)).exp();
        for i in 0..=PARTS {
            let x = i as f32 / PARTS as f32;
            let rough = ((i * 7919 % 101) as f32 / 101.0 - 0.5) * 7.0;
            let smooth = -62.0 + 42.0 * hill(x, 0.23, 0.13) + 24.0 * hill(x, 0.5, 0.17) + 14.0 * hill(x, 0.75, 0.1);
            self.shown[i] = (smooth + rough).max(QUIETEST);
            self.highest[i] = smooth + 6.0;
        }
        self.told = Told { peak: Some(("-9.4".into(), false)), average: Some(-21.3), loudest: Some(105.0) };
        (self.told_since, self.pointer) = (0.0, Some(0.62));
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

    pub fn analyzer_panel(&self, strip: Strip, name: &str, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let link = |button: Stateful<gpui::Div>| {
            button
                .rounded(px(3.))
                .text_size(px(11.))
                .text_color(rgb(SECONDARY))
                .hover(|s| s.text_color(rgb(TEXT)))
                .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
        };
        let frozen = self.spectrum.frozen.is_some();
        let freeze = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            let columns = this.history.last(strip.place(), COLUMNS);
            this.spectrum.frozen = if this.spectrum.frozen.is_some() { None } else { Some(columns) };
            cx.notify();
        };
        let freeze = self
            .pressable("analyzer-freeze".into(), Role::Switch, "Freeze".into(), freeze, cx)
            .aria_toggled(if frozen { Toggled::True } else { Toggled::False });
        let freeze =
            link(freeze).when(frozen, |b| b.text_color(rgb(TEXT))).child(if frozen { "Go on" } else { "Freeze" });
        let close = self.pressable("analyzer-close".into(), Role::Button, "Close".into(), Self::close_menu, cx);
        let title = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .text_size(px(13.))
            .child(div().flex_1().min_w_0().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(name.to_owned()))
            .child(freeze)
            .child(link(close).p(px(3.)).child(icon(9., SECONDARY, CROSS)));
        let told = &self.spectrum.told;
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
        let columns = self.spectrum.frozen.clone().unwrap_or_else(|| self.history.last(strip.place(), COLUMNS));
        let wave =
            div().flex_none().h(px(48.)).rounded(px(6.)).overflow_hidden().bg(rgb(TRACK)).child(waveform(columns));
        let times = div()
            .flex()
            .justify_between()
            .mt(px(-5.))
            .text_size(px(11.))
            .text_color(rgb(SECONDARY))
            .child(format!("{LENGTH:.0} seconds ago"))
            .child(if frozen { "When it was frozen" } else { "Now" });
        let panel = div()
            .id("analyzer")
            .role(Role::Dialog)
            .aria_label(format!("Analyzer of {name}"))
            .track_focus(focus)
            .tab_stop(true)
            .occlude()
            .w(px((986.0f32).min(self.room - 16.0)))
            .h(px(382.))
            .p(px(16.))
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .shadow_lg()
            .bg(rgb(POPUP))
            .text_color(rgb(TEXT))
            .child(title)
            .child(self.option_tabs(strip, List::Analyzer(strip), cx))
            .child(div().flex().gap(px(20.)).child(self.frequencies(cx)).child(numbers))
            .child(wave)
            .child(times);
        deferred(anchored().snap_to_window_with_margin(px(8.)).child(panel)).with_priority(2).into_any_element()
    }

    fn frequencies(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (shown, highest) = (self.spectrum.shape(), heights(&self.spectrum.highest));
        let mixer = cx.entity().downgrade();
        let draw = move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut gpui::App| {
            paint_area(bounds, &shown, 0.0, rgba(METER[0], 0.35), window);
            paint_line(bounds, &highest, 1.0, rgb(SECONDARY), window);
            paint_line(bounds, &shown, 1.5, rgb(METER[0]), window);
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    let x = (e.position.x - bounds.left()) / bounds.size.width;
                    let inside = bounds.contains(&e.position).then_some(x);
                    let _ = mixer.update(cx, |this, _| this.spectrum.pointer = inside);
                }
            });
        };
        let line = |colour: u32| div().absolute().bg(rgb(colour));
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
        let marks = [
            (50.0, "50"),
            (100.0, "100"),
            (200.0, "200"),
            (500.0, "500"),
            (1000.0, "1k"),
            (2000.0, "2k"),
            (5000.0, "5k"),
            (10_000.0, "10k"),
        ];
        let marks = marks.map(|(hz, text)| {
            // each tenfold stands out a little
            let main = hz == 100.0 || hz == 1000.0 || hz == 10_000.0;
            div()
                .absolute()
                .top_0()
                .h_full()
                .left(relative(across(hz)))
                .border_l_1()
                .border_color(rgb(if main { BUTTON } else { STRIP }))
                .pl(px(3.))
                .flex()
                .items_end()
                .text_size(px(9.))
                .text_color(rgb(SECONDARY))
                .child(text)
        });
        let under = self.spectrum.pointer.map(|x| {
            let level = self.spectrum.level(x);
            let quiet = if level <= QUIETEST { "below " } else { "" };
            let text = format!("{}   {quiet}{level:.0} dB", hertz(frequency(x)));
            let tip = div()
                .absolute()
                .top(px(10.))
                .h(px(20.))
                .px(px(8.))
                .flex()
                .items_center()
                .whitespace_nowrap()
                .rounded(px(4.))
                .bg(rgb(HIGHLIGHT))
                .text_size(px(11.))
                .child(text);
            // on the side where there's room
            let tip = if x < 0.8 { tip.left(px(8.)) } else { tip.right(px(8.)) };
            line(TEXT).top_0().h_full().w(px(1.)).left(relative(x)).child(tip)
        });
        div()
            .debug_selector(|| "analyzer-frequencies".into())
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(196.))
            .rounded(px(6.))
            .overflow_hidden()
            .bg(rgb(TRACK))
            .children(marks)
            .children(levels)
            .child(canvas(|_, _, _| (), draw).absolute().size_full())
            .children(under)
    }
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
                let found = s.loudest.unwrap() as f64;
                assert!((found / hz - 1.0).abs() < 0.01, "{hz} Hz at {rate}: {found}");
                let (wanted, top) = (decibels(level), s.shown.iter().copied().fold(QUIETEST, f32::max));
                // Hann's window shows a tone between two of its frequencies up to 1.4 dB too quiet
                assert!((-1.6..0.1).contains(&(top - wanted)), "{hz} Hz at {rate}: {top} instead of {wanted}");
                let at = s.level(across(hz as f32));
                assert!((at - top).abs() < 1.5, "{hz} Hz at {rate}: {at} there, {top} at most");
                // three octaves away it's silent
                assert!(s.level(across(hz as f32 / 8.0).max(0.0)) < wanted - 50.0 || hz < 100.0);
            }
        }
    }
}

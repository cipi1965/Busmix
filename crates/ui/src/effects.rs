//! The panel with the effects of an input or a bus, from the design (FigCraft, "Effects", "Effects of
//! buses", "Equalizer with six bands", "Meters and analyzer", "Ducking and noise removal" and "Noise removal on buses").

use crate::analyzer::{paint_area, paint_line};
use crate::look::*;
use crate::mixer::{Held, Mixer};
use crate::options::{EDGE, link};
use crate::strips::{DOWN, TICK, icon};
use crate::typing::{Value, number};
use busmix_io::Strip;
use busmix_io::engine::{Ducking, Effects, Equalizer, NoiseRemoval, Param, STEEPEST_SHELF};
use gpui::{
    AccessibleAction, AnyElement, Bounds, Context, Div, KeyDownEvent, MouseButton, MouseDownEvent, Rgba, Role,
    ScrollEvent, SharedString, Stateful, Toggled, Window, anchored, canvas, deferred, div, point, prelude::*, px, rgb,
};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// The point of a band that's off, and the sound behind the curve
const OFF_POINT: u32 = 0x5b606b;
const SIDE: f32 = 180.0;
const GRAPH: [f32; 2] = [340.0, 140.0];
/// What's below and over the graph
const AROUND: f32 = 132.0;
/// Between the columns
const GAP: f32 = 24.0;
/// The curve's points: two for each pixel, as the narrowest bells are only a few pixels wide
const STEPS: usize = 680;
pub const CROSS: &[&[(f32, f32)]] = &[&[(0.0, 0.0), (1.0, 1.0)], &[(1.0, 0.0), (0.0, 1.0)]];
/// The reduction that fills the compressor's meters, in dB
pub const MOST: f32 = 24.0;

/// A setting with a slider.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Dial {
    Noise,
    GateThreshold,
    GateRange,
    GateHold,
    GateRelease,
    Threshold,
    Ratio,
    Attack,
    Release,
    Makeup,
    DuckThreshold,
    DuckRange,
    DuckAttack,
    DuckHold,
    DuckRelease,
    Ceiling,
    LimiterRelease,
    /// Of a band of the equalizer
    Frequency(Band),
    /// Of one that isn't a cut
    Gain(Band),
    /// Of one that isn't a cut
    Width(Band),
}

/// How values are spread over a path.
#[derive(Clone, Copy, PartialEq)]
enum Scale {
    Even,
    /// Evenly over ratios, as with frequencies
    Ratios,
    /// More room for small values, down to zero
    Squares,
}

fn position(range: &RangeInclusive<f32>, scale: Scale, value: f32) -> f32 {
    let (low, high) = (*range.start(), *range.end());
    match scale {
        Scale::Even => (value - low) / (high - low),
        Scale::Ratios => (value / low).ln() / (high / low).ln(),
        Scale::Squares => ((value - low) / (high - low)).sqrt(),
    }
}
fn value(range: &RangeInclusive<f32>, scale: Scale, position: f32) -> f32 {
    let (low, high, position) = (*range.start(), *range.end(), position.clamp(0.0, 1.0));
    match scale {
        Scale::Even => low + (high - low) * position,
        Scale::Ratios => low * (high / low).powf(position),
        Scale::Squares => low + (high - low) * position * position,
    }
}
/// As a person would choose it: with two or three digits, and at most one after the point.
pub fn tidy(value: f32) -> f32 {
    let step = match value.abs() {
        v if v < 10.0 => 0.1,
        v if v < 100.0 => 1.0,
        v if v < 1000.0 => 5.0,
        _ => 50.0,
    };
    // whole tenths, which 0.1 itself isn't
    ((value / step).round() * step * 10.0).round() / 10.0
}
/// With as few digits after the point as it has, up to so many
pub fn digits(value: f32, least: usize, most: usize) -> String {
    let text = format!("{:.most$}", value + 0.0);
    let (mut all, mut left) = (text.as_str(), most);
    while left > least && all.ends_with('0') {
        all = &all[..all.len() - 1];
        left -= 1;
    }
    all.trim_end_matches('.').to_owned()
}
pub fn hertz(value: f32) -> String {
    if value < 1000.0 { format!("{value:.0} Hz") } else { format!("{:.1} kHz", value / 1000.0) }
}

impl Dial {
    fn param(self, e: &Effects) -> &Param {
        match self {
            Dial::Noise => &e.noise.amount,
            Dial::GateThreshold => &e.gate.threshold,
            Dial::GateRange => &e.gate.range,
            Dial::GateHold => &e.gate.hold,
            Dial::GateRelease => &e.gate.release,
            Dial::Threshold => &e.compressor.threshold,
            Dial::Ratio => &e.compressor.ratio,
            Dial::Attack => &e.compressor.attack,
            Dial::Release => &e.compressor.release,
            Dial::Makeup => &e.compressor.makeup,
            Dial::DuckThreshold => &e.ducking.threshold,
            Dial::DuckRange => &e.ducking.range,
            Dial::DuckAttack => &e.ducking.attack,
            Dial::DuckHold => &e.ducking.hold,
            Dial::DuckRelease => &e.ducking.release,
            Dial::Ceiling => &e.limiter.ceiling,
            Dial::LimiterRelease => &e.limiter.release,
            Dial::Frequency(band) => band.params(&e.equalizer).hz,
            Dial::Gain(band) => band.params(&e.equalizer).level.expect("cuts have no gain").0,
            Dial::Width(band) => band.params(&e.equalizer).level.expect("cuts have no width").1,
        }
    }
    /// What it can be now: shelves can't be as narrow as bells
    fn range(self, e: &Effects) -> RangeInclusive<f32> {
        let range = self.param(e).range();
        match self {
            Dial::Width(band) if band.is_shelf(&e.equalizer) => *range.start()..=STEEPEST_SHELF,
            _ => range.clone(),
        }
    }
    fn get(self, e: &Effects) -> f32 {
        self.param(e).get().min(*self.range(e).end())
    }
    /// Where it is on its path, 0 to 1
    fn position(self, e: &Effects) -> f32 {
        position(&self.range(e), self.scale(), self.get(e))
    }
    fn scale(self) -> Scale {
        match self {
            Dial::GateRelease
            | Dial::Ratio
            | Dial::Attack
            | Dial::Release
            | Dial::DuckAttack
            | Dial::DuckRelease
            | Dial::LimiterRelease
            | Dial::Frequency(_)
            | Dial::Width(_) => Scale::Ratios,
            Dial::GateHold | Dial::DuckHold => Scale::Squares,
            _ => Scale::Even,
        }
    }
    /// What values on an even scale are whole numbers of
    fn step(self) -> f32 {
        if matches!(self, Dial::Gain(_)) { 0.5 } else { 1.0 }
    }
    fn name(self) -> &'static str {
        match self {
            Dial::Noise => "Turns noise down by",
            Dial::GateThreshold | Dial::Threshold | Dial::DuckThreshold => "Threshold",
            Dial::GateRange | Dial::DuckRange => "Turns down by",
            Dial::GateHold => "Stays open",
            Dial::GateRelease => "Closes in",
            Dial::Ratio => "Ratio",
            Dial::Attack => "Reacts in",
            Dial::Release | Dial::LimiterRelease => "Lets go in",
            Dial::Makeup => "Louder by",
            Dial::DuckAttack => "Goes down in",
            Dial::DuckHold => "Stays down",
            Dial::DuckRelease => "Comes back in",
            Dial::Ceiling => "Never above",
            Dial::Frequency(_) => "Frequency",
            Dial::Gain(_) => "Gain",
            Dial::Width(_) => "Width",
        }
    }
    fn is_time(self) -> bool {
        matches!(
            self,
            Dial::GateHold
                | Dial::GateRelease
                | Dial::Attack
                | Dial::Release
                | Dial::DuckAttack
                | Dial::DuckHold
                | Dial::DuckRelease
                | Dial::LimiterRelease
        )
    }
    fn text(self, e: &Effects) -> String {
        let value = self.get(e);
        match self {
            _ if self.is_time() => format!("{} ms", digits(value, 0, 1)),
            // it may not find all of it
            Dial::Noise => format!("up to {} dB", digits(value, 0, 1)),
            Dial::Ratio => format!("{} : 1", digits(value, 0, 1)),
            Dial::Frequency(_) if value >= 1000.0 => format!("{} kHz", digits(value / 1000.0, 1, 2)),
            Dial::Frequency(_) => hertz(value),
            Dial::Gain(_) => format!("{value:+.1} dB"),
            Dial::Width(_) => digits(value, 1, 2),
            _ => format!("{} dB", digits(value, 0, 1)),
        }
    }
    /// The same without words before it, to be typed over
    pub fn short(self, e: &Effects) -> String {
        self.text(e).trim_start_matches("up to ").to_owned()
    }
    /// Sets what was typed, if it's a value of this kind, with or without its unit.
    pub fn set_text(self, e: &Effects, text: &str) {
        let Some((value, unit)) = number(text.trim_start_matches("up to ")) else { return };
        let value = match (self, unit.as_str()) {
            (Dial::Ratio, "" | ":1") => (value * 10.0).round() / 10.0,
            (Dial::Frequency(_), "" | "hz") => value.round(),
            (Dial::Frequency(_), "k" | "khz") => (value * 1000.0).round(),
            (Dial::Width(_), "") => (value * 100.0).round() / 100.0,
            (Dial::Ratio | Dial::Frequency(_) | Dial::Width(_), _) => return,
            (_, "" | "ms") if self.is_time() => (value * 10.0).round() / 10.0,
            (_, "s") if self.is_time() => (value * 1000.0).round(),
            (_, "" | "db") if !self.is_time() => (value * 10.0).round() / 10.0,
            _ => return,
        };
        self.param(e).set(value.min(*self.range(e).end()));
    }
    pub fn set_position(self, e: &Effects, position: f32) {
        let param = self.param(e);
        let value = value(&self.range(e), self.scale(), position);
        let step = self.step();
        param.set(if self.scale() == Scale::Even { (value / step).round() * step } else { tidy(value) });
    }
    /// One step of the keyboard up or down.
    fn nudge(self, e: &Effects, by: f32) {
        let param = self.param(e);
        if self.scale() == Scale::Even {
            let step = self.step();
            param.set(((param.get() / step).round() + by) * step);
            return;
        }
        // small steps can disappear in rounding
        let (before, from) = (param.get(), self.position(e));
        for n in 1..=10 {
            self.set_position(e, from + by * 0.02 * n as f32);
            if param.get() != before {
                break;
            }
        }
    }
}

/// A part of the equalizer, with a point on its curve.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Band {
    Cut,
    Low,
    LowMid,
    /// In the setup, it's the one called mid
    HighMid,
    High,
    HighCut,
}

/// The settings of a band.
struct Params<'a> {
    on: &'a AtomicBool,
    hz: &'a Param,
    /// Its gain and width, if it isn't a cut
    level: Option<(&'a Param, &'a Param)>,
    /// Whether it's of the second of two kinds, what they are together, and each
    kind: Option<(&'a AtomicBool, &'static str, [&'static str; 2])>,
}

/// Where a frequency is on the graph, 0 to 1, from 20 Hz to 20 kHz.
pub fn across(hz: f32) -> f32 {
    (hz / 20.0).log10() / 3.0
}
pub fn frequency(across: f32) -> f32 {
    20.0 * 1000f32.powf(across)
}
/// Where a gain is on the graph, 0 to 1, from -18 to 18 dB.
fn up(db: f32) -> f32 {
    (db + 18.0) / 36.0
}

impl Band {
    const ALL: [Band; 6] = [Band::Cut, Band::Low, Band::LowMid, Band::HighMid, Band::High, Band::HighCut];

    fn name(self) -> &'static str {
        match self {
            Band::Cut => "Low cut",
            Band::Low => "Low",
            Band::LowMid => "Low mid",
            Band::HighMid => "High mid",
            Band::High => "High",
            Band::HighCut => "High cut",
        }
    }
    fn params(self, e: &Equalizer) -> Params<'_> {
        const SHAPES: [&str; 2] = ["Shelf", "Bell"];
        const SLOPES: [&str; 2] = ["12 dB", "24 dB"];
        let (on, hz, level, kind) = match self {
            Band::Cut => (&e.cutting, &e.cut, None, Some((&e.cut_steep, "Per octave", SLOPES))),
            Band::Low => (&e.low_on, &e.low, Some((&e.low_gain, &e.low_q)), Some((&e.low_bell, "", SHAPES))),
            Band::LowMid => (&e.low_mid_on, &e.low_mid, Some((&e.low_mid_gain, &e.low_mid_q)), None),
            Band::HighMid => (&e.mid_on, &e.mid, Some((&e.mid_gain, &e.mid_q)), None),
            Band::High => (&e.high_on, &e.high, Some((&e.high_gain, &e.high_q)), Some((&e.high_bell, "", SHAPES))),
            Band::HighCut => (&e.high_cutting, &e.high_cut, None, Some((&e.high_cut_steep, "Per octave", SLOPES))),
        };
        Params { on, hz, level, kind }
    }
    fn colour(self) -> u32 {
        BANDS[self as usize]
    }
    fn is_cut(self) -> bool {
        matches!(self, Band::Cut | Band::HighCut)
    }
    fn is_shelf(self, e: &Equalizer) -> bool {
        match self {
            Band::Low => !e.low_bell.load(Relaxed),
            Band::High => !e.high_bell.load(Relaxed),
            _ => false,
        }
    }
    fn dials(self) -> Vec<Dial> {
        let all = [Dial::Frequency(self), Dial::Gain(self), Dial::Width(self)];
        all[..if self.is_cut() { 1 } else { 3 }].to_vec()
    }
    /// What's typed for its point: the gain, if it has one
    fn typed(self) -> Dial {
        if self.is_cut() { Dial::Frequency(self) } else { Dial::Gain(self) }
    }
    fn place(self, e: &Equalizer, rate: u32) -> [f32; 2] {
        let Params { on, hz, level, .. } = self.params(e);
        let db = match level {
            Some((gain, _)) => gain.get(),
            None if on.load(Relaxed) => e.response(hz.get(), rate as f32).clamp(-18.0, 18.0),
            None => 0.0,
        };
        [across(hz.get()), up(db)]
    }
    pub fn move_to(self, e: &Effects, x: f32, y: f32) {
        let Params { on, hz, level, .. } = self.params(&e.equalizer);
        hz.set(tidy(frequency(x)));
        if let Some((gain, _)) = level {
            gain.set(((y * 36.0 - 18.0) * 2.0).round() / 2.0);
        }
        // whoever moves it wants to hear it
        on.store(true, Relaxed);
    }
    fn reset(self, e: &Equalizer) {
        let Params { hz, level, .. } = self.params(e);
        hz.reset();
        level.into_iter().for_each(|(gain, width)| {
            gain.reset();
            width.reset();
        });
    }
    /// For those who can't see it
    fn text(self, e: &Equalizer) -> String {
        let Params { on, hz, level, .. } = self.params(e);
        let gain = level.map(|(gain, _)| format!(", {:+.1} dB", gain.get())).unwrap_or_default();
        let off = if on.load(Relaxed) { "" } else { ", off" };
        format!("{}, {}{gain}{off}", self.name(), hertz(hz.get()))
    }
}

/// What the panel's meters show, in dB.
pub struct Shown {
    level: f32,
    /// By the limiter
    limited: f32,
    /// Of the inputs that ducking listens to
    heard: f32,
}
impl Default for Shown {
    fn default() -> Self {
        Self { level: -80.0, limited: 0.0, heard: -80.0 }
    }
}
impl Shown {
    pub fn update(&mut self, e: &Effects, fall: f32) {
        let level = |peak: f32, before: f32| (20.0 * peak.log10()).max(before - fall).clamp(-80.0, 0.0);
        self.level = level(e.take_peak(), self.level);
        self.heard = level(e.ducking.take_level(), self.heard);
        self.limited = e.limiter.take_reduction().max(self.limited - fall).clamp(0.0, MOST);
    }
}

#[derive(Clone, Copy)]
pub enum Effect {
    Noise,
    Gate,
    Equalizer,
    Compressor,
    Ducking,
    Limiter,
}
impl Effect {
    /// Those of a strip, in the order the sound goes through them
    pub fn all(strip: Strip) -> &'static [Effect] {
        match strip {
            Strip::Input(_) => &[Effect::Noise, Effect::Gate, Effect::Equalizer, Effect::Compressor, Effect::Ducking],
            Strip::Bus(_) => &[Effect::Noise, Effect::Equalizer, Effect::Compressor, Effect::Ducking, Effect::Limiter],
        }
    }
    /// For element IDs, on a button, and in full
    pub fn names(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Effect::Noise => ("noise", "Noise", "Noise removal"),
            Effect::Gate => ("gate", "Gate", "Gate"),
            Effect::Equalizer => ("equalizer", "EQ", "Equalizer"),
            Effect::Compressor => ("compressor", "Comp", "Compressor"),
            Effect::Ducking => ("ducking", "Duck", "Ducking"),
            Effect::Limiter => ("limiter", "Limit", "Limiter"),
        }
    }
    pub fn on(self, e: &Effects) -> &AtomicBool {
        match self {
            Effect::Noise => &e.noise.on,
            Effect::Gate => &e.gate.on,
            Effect::Equalizer => &e.equalizer.on,
            Effect::Compressor => &e.compressor.on,
            Effect::Ducking => &e.ducking.on,
            Effect::Limiter => &e.limiter.on,
        }
    }
}

/// A list in the panel, of what ducking goes by
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Reach {
    /// The inputs it listens to
    Listens,
    /// The buses an input goes down in
    Acts,
}

impl Reach {
    /// Whether everything is chosen, and what is, a bit each
    fn chosen(self, ducking: &Ducking) -> (bool, u64) {
        match self {
            Reach::Listens => (false, ducking.listens.load(Relaxed)),
            Reach::Acts => (ducking.everywhere.load(Relaxed), ducking.only.load(Relaxed)),
        }
    }
    /// Chooses one, or not any more. None is all of them.
    fn choose(self, ducking: &Ducking, which: Option<usize>) {
        match (self, which) {
            (Reach::Listens, Some(input)) => {
                ducking.listens.fetch_xor(1 << input, Relaxed);
            }
            (Reach::Listens, None) => {}
            // the first one that's chosen instead of all is the only one
            (Reach::Acts, Some(bus)) if ducking.everywhere.swap(false, Relaxed) => {
                ducking.only.store(1 << bus, Relaxed);
            }
            (Reach::Acts, Some(bus)) => {
                ducking.only.fetch_xor(1 << bus, Relaxed);
            }
            (Reach::Acts, None) => ducking.everywhere.store(true, Relaxed),
        }
    }
}

pub fn bar(top: f32, left: f32, width: f32, height: f32, colour: u32) -> Div {
    let bar = div().absolute().top(px(top)).left(px(left)).w(px(width)).h(px(height));
    bar.rounded(px(height / 2.0)).bg(rgb(colour))
}

/// Makes something to press look like a switch.
pub fn drawn_switch(what: Stateful<Div>, on: bool) -> Stateful<Div> {
    what.aria_toggled(if on { Toggled::True } else { Toggled::False })
        .relative()
        .flex_none()
        .w(px(28.))
        .h(px(16.))
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(if on { LIT.0 } else { HIGHLIGHT }))
        .focus_visible(|s| s.border_color(rgb(PHYSICAL.0)))
        .bg(rgb(if on { LIT.0 } else { HIGHLIGHT }))
        .child(bar(1., if on { 13. } else { 1. }, 12., 12., if on { LIT.1 } else { SECONDARY }))
}

impl Mixer {
    fn effects(&self, strip: Strip) -> &Effects {
        strip.effects(self.controls())
    }

    fn change(&mut self, strip: Strip, cx: &mut Context<Self>, change: impl FnOnce(&Effects)) {
        self.touch_key();
        change(self.effects(strip));
        cx.notify();
    }

    /// Keys, scrolling and screen readers, for something that has a dial.
    fn turnable(&self, what: Stateful<Div>, strip: Strip, dial: Dial, cx: &mut Context<Self>) -> Stateful<Div> {
        let (value, range) = (dial.get(self.effects(strip)), dial.range(self.effects(strip)));
        let (more, less) = (cx.entity().downgrade(), cx.entity().downgrade());
        what.aria_numeric_value(value as f64)
            .aria_min_numeric_value(*range.start() as f64)
            .aria_max_numeric_value(*range.end() as f64)
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = more.update(cx, |this, cx| this.change(strip, cx, |e| dial.nudge(e, 1.0)));
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = less.update(cx, |this, cx| this.change(strip, cx, |e| dial.nudge(e, -1.0)));
            })
            .on_mouse_down(MouseButton::Right, Self::typing_click(Value::Dial(strip, dial), cx))
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                let by = match e.keystroke.key.as_str() {
                    "up" | "right" => 1.0,
                    "down" | "left" => -1.0,
                    "enter" => {
                        this.type_value(Value::Dial(strip, dial), window, cx);
                        return cx.stop_propagation();
                    }
                    _ => return,
                };
                this.change(strip, cx, |e| dial.nudge(e, by));
                // it would go to the next one
                cx.stop_propagation();
            }))
            .on_scroll(cx.listener(move |this, e, _, cx| this.scroll(strip, dial, e, cx)))
    }

    fn dial(&self, strip: Strip, dial: Dial, width: f32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let effects = self.effects(strip);
        let at = dial.position(effects);
        let path = width - 12.0;
        let number = self.typed_number(Value::Dial(strip, dial), dial.text(effects), true, cx);
        let id = format!("dial-{dial:?}");
        let selector = id.clone();
        let slider = div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .role(Role::Slider)
            .aria_label(format!("{}, {}", dial.name(), dial.text(effects)))
            .focusable()
            .tab_stop(true)
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(30.))
            .cursor_pointer()
            .rounded(px(3.))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    if e.click_count == 2 {
                        this.drag = None;
                        this.change(strip, cx, |e| dial.param(e).reset());
                        return;
                    }
                    let at = dial.position(this.effects(strip));
                    this.hold(Held::Dial(strip, dial), e.position, [at, 0.0], [path, f32::INFINITY]);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(11.))
                    .text_color(rgb(SECONDARY))
                    .child(dial.name())
                    .child(div().text_color(rgb(TEXT)).child(number)),
            )
            .child(bar(20., 0., width, 4., TRACK))
            .child(bar(20., 0., 6. + path * at, 4., SECONDARY))
            .child(bar(16., path * at, 12., 12., KNOB));
        self.turnable(slider, strip, dial, cx)
    }

    fn switch(&self, strip: Strip, effect: Effect, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (id, _, name) = effect.names();
        let on = effect.on(self.effects(strip)).load(Relaxed);
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.change(strip, cx, |e| {
                effect.on(e).fetch_xor(true, Relaxed);
            });
        };
        let switch = drawn_switch(self.pressable(format!("switch-{id}"), Role::Switch, name.into(), press, cx), on);
        div()
            .flex_none()
            .h(px(18.))
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(13.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(if on { TEXT } else { SECONDARY }))
            .child(name)
            .children(matches!(effect, Effect::Noise).then(|| {
                let late = format!("+{:.0} ms", NoiseRemoval::delay(self.layout.sound.rate));
                let late = div().flex_1().pr(px(8.)).flex().justify_end().child(late);
                late.text_size(px(11.)).font_weight(gpui::FontWeight::NORMAL).text_color(rgb(SECONDARY))
            }))
            .child(switch)
    }

    /// What ducking goes by, and what's chosen of it. Opens the list.
    fn reach(&self, strip: Strip, reach: Reach, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let layout = &self.layout;
        let (id, what, title, all, none, many) = match reach {
            Reach::Listens => ("listens", "Listens to", "Goes down while it hears", None, "No input", "inputs"),
            Reach::Acts => ("acts", "Acts on", "Goes down in", Some("All buses"), "No bus", "buses"),
        };
        let choices: Vec<(usize, String)> = match reach {
            Reach::Listens => {
                let others = layout.inputs.iter().filter(|i| Strip::Input(i.index) != strip);
                others.map(|i| (i.index, i.name.clone())).collect()
            }
            Reach::Acts => layout.buses.iter().map(|b| (b.index, b.name.clone())).collect(),
        };
        let (every, some) = reach.chosen(&self.effects(strip).ducking);
        let chosen: Vec<_> = choices.iter().filter(|(i, _)| some & 1 << i != 0).collect();
        let shown = match (all, &chosen[..]) {
            (Some(all), _) if every => all.to_owned(),
            (_, []) => none.to_owned(),
            (_, [(_, name)]) => name.clone(),
            (_, several) => format!("{} {many}", several.len()),
        };
        let open = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.reach = if this.reach == Some(reach) { None } else { Some(reach) };
            cx.notify();
        };
        let button = self
            .pressable(format!("ducking-{id}"), Role::Button, format!("{what} {shown}"), open, cx)
            .w(px(110.))
            .h(px(24.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(HIGHLIGHT))
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .bg(rgb(HIGHLIGHT))
            .hover(|s| s.bg(rgb(POPUP_BORDER)))
            .text_color(rgb(TEXT))
            .child(div().flex_1().min_w_0().truncate().child(shown))
            .child(icon(9., SECONDARY, DOWN));
        let list = (self.reach == Some(reach)).then(|| {
            let all = all.map(|all| (None, all.to_owned(), every));
            let ones = choices.iter().map(|(i, name)| (Some(*i), name.clone(), !every && some & 1 << i != 0));
            let mut rows: Vec<_> = all
                .into_iter()
                .chain(ones)
                .map(|(which, name, chosen)| {
                    let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        this.change(strip, cx, |e| reach.choose(&e.ducking, which));
                    };
                    let id = which.map_or("all".to_owned(), |i| i.to_string());
                    self.pressable(format!("reach-{id}"), Role::MenuItemCheckBox, name.clone(), press, cx)
                        .aria_toggled(if chosen { Toggled::True } else { Toggled::False })
                        .flex_none()
                        .h(px(28.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(5.))
                        .hover(|s| s.bg(rgb(HIGHLIGHT)))
                        .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                        .child(div().flex_1().min_w_0().truncate().child(name))
                        .children(chosen.then(|| icon(10., TEXT, TICK)))
                        .into_any_element()
                })
                .collect();
            if rows.is_empty() {
                rows.push(div().px(px(8.)).py(px(6.)).child("There are no other inputs").into_any_element());
            }
            let close = cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.reach = None;
                cx.stop_propagation();
                cx.notify();
            });
            // a click anywhere else closes only this list
            let cover = div().id("reach-cover").w(px(10_000.)).h(px(10_000.)).occlude();
            let cover = anchored().position(point(px(0.), px(0.))).child(cover.on_mouse_down(MouseButton::Left, close));
            let list = div()
                .id("reach")
                .role(Role::Menu)
                .aria_label(title)
                .occlude()
                .w(px(200.))
                .p(px(5.))
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(POPUP_BORDER))
                .shadow_lg()
                .bg(rgb(POPUP))
                .text_size(px(12.))
                .text_color(rgb(TEXT))
                .child(div().px(px(7.)).pb(px(4.)).text_size(px(11.)).text_color(rgb(SECONDARY)).child(title))
                .child(div().id("reach-rows").max_h(px(280.)).overflow_y_scroll().flex().flex_col().children(rows));
            let list = anchored().snap_to_window_with_margin(px(8.)).child(list);
            div()
                .absolute()
                .top(px(26.))
                .left(px(70.))
                .child(deferred(cover).with_priority(3))
                .child(deferred(list).with_priority(4))
        });
        div()
            .relative()
            .h(px(24.))
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(11.))
            .text_color(rgb(SECONDARY))
            .child(what)
            .child(button)
            .children(list)
    }

    fn graph(&self, strip: Strip, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let [width, height] = self.graph_size();
        let equalizer = &self.effects(strip).equalizer;
        let on = equalizer.on.load(Relaxed);
        let rate = self.layout.sound.rate as f32;
        let parts: Vec<_> =
            (0..=STEPS).map(|i| equalizer.responses(frequency(i as f32 / STEPS as f32), rate)).collect();
        let curve: Vec<f32> = parts.iter().map(|p| up(p.iter().sum())).collect();
        // those that do something, with the chosen one on top
        let mut bands: Vec<_> = (0..Band::ALL.len()).filter(|b| parts.iter().any(|p| p[*b].abs() > 0.05)).collect();
        bands.sort_by_key(|b| Band::ALL[*b] == self.band);
        let shapes: Vec<(usize, Vec<f32>)> =
            bands.into_iter().map(|b| (b, parts.iter().map(|p| up(p[b])).collect())).collect();
        let (sound, chosen) = (self.spectrum.shape(), self.band);
        let draw = move |bounds: Bounds<gpui::Pixels>, (), window: &mut Window, _: &mut gpui::App| {
            paint_area(bounds, &sound, 0.0, Rgba { a: 0.32, ..rgb(OFF_POINT) }, window);
            for (b, shape) in &shapes {
                let (band, colour) = (Band::ALL[*b], rgb(BANDS[*b]));
                let strength = match band {
                    _ if band == chosen => 0.55,
                    // they fill much more than the others
                    _ if band.is_cut() => 0.22,
                    _ => 0.38,
                };
                let strength = if on { strength } else { strength / 2.0 };
                paint_area(bounds, shape, up(0.0), Rgba { a: strength, ..colour }, window);
                if band == chosen && on {
                    paint_line(bounds, shape, 1.0, colour, window);
                }
            }
            paint_line(bounds, &curve, 2.0, rgb(if on { TEXT } else { SECONDARY }), window);
        };
        let levels = [12.0, 6.0, 0.0, -6.0, -12.0].map(|db| {
            let line = div().absolute().left_0().w_full().h(px(1.)).top(px(height * (1.0 - up(db))));
            line.bg(rgb(if db == 0.0 { POPUP_BORDER } else { BUTTON }))
        });
        let frequencies = [(100.0, "100"), (1000.0, "1k"), (10_000.0, "10k")].map(|(hz, text)| {
            div()
                .absolute()
                .top_0()
                .h_full()
                .left(px(width * across(hz)))
                .border_l_1()
                .border_color(rgb(BUTTON))
                .pl(px(3.))
                .flex()
                .items_end()
                .text_size(px(9.))
                .text_color(rgb(SECONDARY))
                .child(text)
        });
        let points = Band::ALL.map(|band| self.point(strip, band, cx));
        div()
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(height))
            .rounded(px(6.))
            .overflow_hidden()
            .bg(rgb(TRACK))
            .children(levels)
            .children(frequencies)
            .child(canvas(|_, _, _| (), draw).absolute().size_full())
            .children(points)
    }

    fn point(&self, strip: Strip, band: Band, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let equalizer = &self.effects(strip).equalizer;
        let [x, y] = band.place(equalizer, self.layout.sound.rate);
        let off = !band.params(equalizer).on.load(Relaxed);
        let colour = if off { OFF_POINT } else { band.colour() };
        let id = format!("point-{band:?}");
        let selector = id.clone();
        // larger than it looks, to be easy to take
        let side = 20.0;
        let graph = self.graph_size();
        let point = div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .role(Role::Slider)
            .aria_label(band.text(equalizer))
            .focusable()
            .tab_stop(true)
            .absolute()
            .left(px(graph[0] * x - side / 2.0))
            .top(px(graph[1] * (1.0 - y) - side / 2.0))
            .size(px(side))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .rounded(px(side / 2.0))
            .focus_visible(|s| s.bg(rgb(POPUP_BORDER)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.band = band;
                    if e.click_count == 2 {
                        this.drag = None;
                        this.change(strip, cx, |e| band.reset(&e.equalizer));
                        return;
                    }
                    let place = band.place(&this.effects(strip).equalizer, this.layout.sound.rate);
                    this.hold(Held::Point(strip, band), e.position, place, this.graph_size());
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.band = band;
                    this.type_value(Value::Dial(strip, band.typed()), window, cx);
                }),
            )
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                let (sideways, upwards) = match e.keystroke.key.as_str() {
                    "right" => (1.0, 0.0),
                    "left" => (-1.0, 0.0),
                    "up" => (0.0, 0.5),
                    "down" => (0.0, -0.5),
                    "enter" => {
                        this.band = band;
                        this.type_value(Value::Dial(strip, band.typed()), window, cx);
                        return cx.stop_propagation();
                    }
                    _ => return,
                };
                this.band = band;
                this.change(strip, cx, |e| {
                    let Params { hz, level, .. } = band.params(&e.equalizer);
                    if sideways != 0.0 {
                        hz.set(tidy(hz.get() * 1.06f32.powf(sideways)));
                    } else if let Some((gain, _)) = level {
                        gain.set(gain.get() + upwards);
                    }
                });
                cx.stop_propagation();
            }))
            .child(
                div()
                    .size(px(if band == self.band { 14. } else { 12. }))
                    .rounded(px(7.))
                    .bg(rgb(colour))
                    .when(band == self.band, |d| d.border_2().border_color(rgb(TEXT))),
            );
        if band.is_cut() {
            return point;
        }
        point.on_scroll(cx.listener(move |this, e, _, cx| this.scroll(strip, Dial::Width(band), e, cx)))
    }

    /// Turns a dial by scrolling, in whole steps.
    fn scroll(&mut self, strip: Strip, dial: Dial, e: &ScrollEvent, cx: &mut Context<Self>) {
        let by = e.delta.pixel_delta(px(20.));
        if by.x.abs() > by.y.abs() {
            // sideways it's for the panel
            return;
        }
        self.scrolled += f32::from(by.y) / 10.0;
        let steps = self.scrolled.trunc();
        if steps != 0.0 {
            self.scrolled -= steps;
            self.change(strip, cx, |e| dial.nudge(e, steps));
        }
        cx.stop_propagation();
    }

    /// Chooses the band whose settings are shown.
    fn band_button(&self, strip: Strip, band: Band, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.band = band;
            cx.notify();
        };
        let equalizer = &self.effects(strip).equalizer;
        let label = band.text(equalizer);
        let colour = if band.params(equalizer).on.load(Relaxed) { band.colour() } else { OFF_POINT };
        let (back, front) = if band == self.band { (HIGHLIGHT, TEXT) } else { (STRIP, SECONDARY) };
        self.pressable(format!("band-{band:?}"), Role::RadioButton, label, press, cx)
            .aria_toggled(if band == self.band { Toggled::True } else { Toggled::False })
            .flex_1()
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(back))
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .bg(rgb(back))
            .text_size(px(10.))
            .text_color(rgb(front))
            .relative()
            .child(band.name())
            .child(div().absolute().bottom_0().left(px(4.)).right(px(4.)).h(px(2.)).rounded(px(1.)).bg(rgb(colour)))
    }

    /// The name of the band that's chosen, what kind it is, and its switch
    fn band_head(&self, strip: Strip, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let band = self.band;
        let Params { on, kind, .. } = band.params(&self.effects(strip).equalizer);
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.change(strip, cx, |e| {
                band.params(&e.equalizer).on.fetch_xor(true, Relaxed);
            });
        };
        let on = on.load(Relaxed);
        let switch = self.pressable("switch-band".into(), Role::Switch, band.name().into(), press, cx);
        let kind = kind.map(|(second, what, names)| {
            let second = second.load(Relaxed);
            let choices = [false, true].map(|is| {
                let name = names[is as usize];
                let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    this.change(strip, cx, |e| {
                        band.params(&e.equalizer).kind.iter().for_each(|(second, ..)| second.store(is, Relaxed));
                    });
                };
                let (back, front) = if second == is { LIT } else { (STRIP, SECONDARY) };
                let label = format!("{name} {}", what.to_lowercase()).trim().to_owned();
                self.pressable(format!("kind-{name}"), Role::RadioButton, label, press, cx)
                    .aria_toggled(if second == is { Toggled::True } else { Toggled::False })
                    .w(px(52.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(rgb(back))
                    .focus_visible(|s| s.border_color(rgb(PHYSICAL.0)))
                    .bg(rgb(back))
                    .text_color(rgb(front))
                    .child(name)
            });
            div()
                .flex()
                .items_center()
                .gap(px(14.))
                .text_size(px(10.))
                .text_color(rgb(SECONDARY))
                .child(what)
                .child(div().flex().rounded(px(5.)).bg(rgb(STRIP)).children(choices))
        });
        div()
            .h(px(18.))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(if on { TEXT } else { SECONDARY }))
                    .child(band.name()),
            )
            .children(kind)
            .child(drawn_switch(switch, on))
    }

    /// Those of a strip, as they're shown
    pub fn dials(&self, strip: Strip) -> Vec<Dial> {
        let band = self.band.dials();
        let compressor = [Dial::Threshold, Dial::Ratio, Dial::Attack, Dial::Release, Dial::Makeup];
        let ducking = [Dial::DuckThreshold, Dial::DuckRange, Dial::DuckAttack, Dial::DuckHold, Dial::DuckRelease];
        let middle = band.into_iter().chain(compressor).chain(ducking);
        let gate = [Dial::Noise, Dial::GateThreshold, Dial::GateRange, Dial::GateHold, Dial::GateRelease];
        match strip {
            Strip::Input(_) => gate.into_iter().chain(middle).collect(),
            Strip::Bus(_) => middle.chain([Dial::Ceiling, Dial::LimiterRelease, Dial::Noise]).collect(),
        }
    }

    /// All the room that the other columns leave
    pub fn graph_size(&self) -> [f32; 2] {
        let [width, height] = self.options_room();
        [(width - 3.0 * (SIDE + GAP)).max(GRAPH[0]), (height - AROUND).max(GRAPH[1])]
    }

    /// The tab, and what's beside its name
    pub fn effects_panel(&self, strip: Strip, cx: &mut Context<Self>) -> (Option<AnyElement>, AnyElement) {
        let effects = self.effects(strip);
        // on the slider's scale, so that its knob is where the mark is
        let path = SIDE - 12.0;
        let level = |db: f32, threshold: Dial| {
            let (level, mark) = ((db + 80.0) / 80.0, threshold.position(effects));
            div()
                .relative()
                .flex_none()
                .h(px(12.))
                .child(bar(3., 0., SIDE, 6., TRACK))
                .children((level > 0.0).then(|| bar(3., 0., 6. + path * level, 6., METER[0])))
                .child(bar(0., 5. + path * mark, 2., 12., TEXT))
        };
        let reduction = |db: f32| {
            let width = SIDE * db / MOST;
            let bars = div().relative().flex_none().h(px(12.)).child(bar(3., 0., SIDE, 6., TRACK));
            bars.child(bar(3., SIDE - width, width, 6., METER[1]))
        };
        let side = |effect: Effect, meter: Div, between: Option<Div>, dials: &[Dial], cx: &mut Context<Self>| {
            let head = self.switch(strip, effect, cx).into_any_element();
            let dials: Vec<_> = dials.iter().map(|d| self.dial(strip, *d, SIDE, cx).into_any_element()).collect();
            div()
                .flex_none()
                .w(px(SIDE))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(head)
                .child(div().h(px(18.)).pt(px(3.)).child(meter))
                .children(between)
                .children(dials)
        };
        let reset = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.change(strip, cx, Effects::reset);
        };
        let reset = self.pressable("effects-reset".into(), Role::Button, "Reset".into(), reset, cx);
        let reset = link(reset).child("Reset");
        let reset = div().flex().items_center().gap(px(24.)).child(self.presets_button(strip, cx)).child(reset);
        let bands = Band::ALL.map(|band| self.band_button(strip, band, cx));
        let dials = self.band.dials();
        let gap = 17.0;
        let width = (self.graph_size()[0] + gap) / dials.len() as f32 - gap;
        let dials: Vec<_> = dials.into_iter().map(|d| self.dial(strip, d, width, cx).into_any_element()).collect();
        let equalizer = div()
            .flex_none()
            .w(px(self.graph_size()[0]))
            .flex()
            .flex_col()
            .child(self.switch(strip, Effect::Equalizer, cx))
            .child(div().mt(px(12.)).child(self.graph(strip, cx)))
            .child(div().mt(px(10.)).flex().gap(px(4.)).children(bands))
            .child(div().mt(px(10.)).child(self.band_head(strip, cx)))
            .child(div().mt(px(10.)).flex().gap(px(gap)).children(dials));
        let compressor = [Dial::Threshold, Dial::Ratio, Dial::Attack, Dial::Release, Dial::Makeup];
        let compressor = side(Effect::Compressor, reduction(self.reduction(strip)), None, &compressor, cx);
        let reaches: &[Reach] = match strip {
            Strip::Input(_) => &[Reach::Listens, Reach::Acts],
            Strip::Bus(_) => &[Reach::Listens],
        };
        let reaches: Vec<_> = reaches.iter().map(|r| self.reach(strip, *r, cx).into_any_element()).collect();
        let reaches = div().flex_none().flex().flex_col().gap(px(4.)).pb(px(6.)).children(reaches);
        let ducking = [Dial::DuckThreshold, Dial::DuckRange, Dial::DuckAttack, Dial::DuckHold, Dial::DuckRelease];
        let heard = level(self.shown.heard, Dial::DuckThreshold);
        let ducking = side(Effect::Ducking, heard, Some(reaches), &ducking, cx);
        // in a narrow window they're scrolled sideways
        let columns = div().id("effects-columns").size_full().overflow_x_scroll().flex().gap(px(GAP));
        let noise = div()
            .w(px(SIDE))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(self.switch(strip, Effect::Noise, cx))
            .child(self.dial(strip, Dial::Noise, SIDE, cx));
        let pile = || div().flex_none().flex().flex_col().gap(px(GAP));
        // in the order the sound goes through them, but for a bus's noise removal, which is where there's room
        let columns = match strip {
            Strip::Input(_) => {
                let gate = [Dial::GateThreshold, Dial::GateRange, Dial::GateHold, Dial::GateRelease];
                let level = level(self.shown.level, Dial::GateThreshold);
                let gate = side(Effect::Gate, level, None, &gate, cx);
                columns.child(pile().child(noise).child(gate)).child(equalizer).child(compressor).child(ducking)
            }
            Strip::Bus(_) => {
                let limiter = [Dial::Ceiling, Dial::LimiterRelease];
                let limiter = side(Effect::Limiter, reduction(self.shown.limited), None, &limiter, cx);
                let note = "For buses with only voices: it takes music away too. It comes first, before the equalizer.";
                let note = div().text_size(px(11.)).text_color(rgb(SECONDARY)).child(note);
                let last = pile().child(limiter).child(noise.child(note));
                columns.child(equalizer).child(compressor).child(ducking).child(last)
            }
        };
        let panel = div().id("effects").size_full().px(px(EDGE)).pb(px(EDGE)).child(columns);
        (Some(reset.into_any_element()), panel.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIALS: [Dial; 17] = [
        Dial::Noise,
        Dial::GateThreshold,
        Dial::GateRange,
        Dial::GateHold,
        Dial::GateRelease,
        Dial::Threshold,
        Dial::Ratio,
        Dial::Attack,
        Dial::Release,
        Dial::Makeup,
        Dial::DuckThreshold,
        Dial::DuckRange,
        Dial::DuckAttack,
        Dial::DuckHold,
        Dial::DuckRelease,
        Dial::Ceiling,
        Dial::LimiterRelease,
    ];

    #[test]
    fn dials_reach_all_values_with_the_mouse_and_the_keyboard() {
        for dial in DIALS.into_iter().chain(Band::ALL.into_iter().flat_map(Band::dials)) {
            let effects = Effects::default();
            let param = dial.param(&effects);
            let (low, high) = dial.range(&effects).into_inner();
            let usual = param.get();
            dial.set_position(&effects, dial.position(&effects));
            // the usual width of a shelf has more digits than are shown
            assert!((param.get() - usual).abs() < 0.01, "{dial:?} moves by itself");
            dial.set_position(&effects, -3.0);
            assert_eq!((param.get(), dial.position(&effects)), (low, 0.0));
            // each key press does something, all the way
            let mut presses = 0;
            while param.get() < high {
                let before = param.get();
                dial.nudge(&effects, 1.0);
                assert!(param.get() > before, "{dial:?} is stuck at {before}");
                presses += 1;
            }
            assert!(presses <= 100, "{dial:?} takes {presses}");
            while param.get() > low {
                let before = param.get();
                dial.nudge(&effects, -1.0);
                assert!(param.get() < before, "{dial:?} is stuck at {before}");
            }
        }
    }

    #[test]
    fn a_bell_goes_narrower_than_a_shelf() {
        let effects = Effects::default();
        let (dial, bell) = (Dial::Width(Band::Low), &effects.equalizer.low_bell);
        bell.store(true, Relaxed);
        dial.set_position(&effects, 1.0);
        assert_eq!(dial.text(&effects), "16.0");
        // as a shelf it shows what's heard, and as a bell again it's as before
        bell.store(false, Relaxed);
        assert_eq!((dial.text(&effects), dial.position(&effects)), ("4.0".into(), 1.0));
        bell.store(true, Relaxed);
        assert_eq!(dial.text(&effects), "16.0");
    }

    #[test]
    fn values_are_read_as_typed() {
        let effects = Effects::default();
        for (dial, text, wanted) in [
            (Dial::Threshold, "-20.5", "-20.5 dB"),
            (Dial::Threshold, "-20 ms", "-20.5 dB"),
            (Dial::Ratio, "3 : 1", "3 : 1"),
            (Dial::Attack, "12,3 ms", "12.3 ms"),
            (Dial::Release, "0.25 s", "250 ms"),
            (Dial::Noise, "up to 30 dB", "up to 30 dB"),
            (Dial::Frequency(Band::HighMid), "3k", "3.0 kHz"),
            (Dial::Frequency(Band::HighMid), "3250", "3.25 kHz"),
            (Dial::Frequency(Band::HighMid), "440 Hz", "440 Hz"),
            (Dial::Gain(Band::HighMid), "4.5", "+4.5 dB"),
            (Dial::Width(Band::HighMid), "0.71", "0.71"),
            // not narrower than a shelf can be
            (Dial::Width(Band::Low), "12", "4.0"),
        ] {
            dial.set_text(&effects, text);
            assert_eq!(dial.text(&effects), wanted, "{text}");
            // what the field starts with means the same
            let before = dial.get(&effects);
            dial.set_text(&effects, &dial.short(&effects));
            assert_eq!(dial.get(&effects), before);
        }
    }

    #[test]
    fn numbers_are_tidy() {
        assert_eq!([0.123, 9.96, 47.4, 152.0, 2512.0].map(tidy), [0.1, 10.0, 47.0, 150.0, 2500.0]);
        assert_eq!([80.0, 999.0, 2500.0].map(hertz), ["80 Hz", "999 Hz", "2.5 kHz"]);
        assert!((frequency(across(440.0)) - 440.0).abs() < 0.1);
    }
}

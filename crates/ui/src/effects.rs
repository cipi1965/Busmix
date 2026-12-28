//! The panel with an input's effects, from the design (FigCraft, "Effects").

use crate::look::*;
use crate::mixer::{Held, List, Mixer};
use crate::strips::icon;
use busmix_io::engine::{Effects, Equalizer, Param};
use gpui::{
    AccessibleAction, AnyElement, Bounds, Context, Div, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    PathBuilder, Role, ScrollEvent, SharedString, Stateful, Toggled, Window, anchored, canvas, deferred, div, point,
    prelude::*, px, rgb,
};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const SIDE: f32 = 180.0;
const GRAPH: [f32; 2] = [340.0, 140.0];
pub const CROSS: &[&[(f32, f32)]] = &[&[(0.0, 0.0), (1.0, 1.0)], &[(1.0, 0.0), (0.0, 1.0)]];
/// The reduction that fills the compressor's meter, in dB
const MOST: f32 = 24.0;

/// A setting with a slider.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Dial {
    GateThreshold,
    GateRange,
    GateHold,
    GateRelease,
    Threshold,
    Ratio,
    Attack,
    Release,
    Makeup,
    /// The width of the equalizer's middle band
    Width,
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

fn position(param: &Param, scale: Scale) -> f32 {
    let (low, high, value) = (*param.range().start(), *param.range().end(), param.get());
    match scale {
        Scale::Even => (value - low) / (high - low),
        Scale::Ratios => (value / low).ln() / (high / low).ln(),
        Scale::Squares => ((value - low) / (high - low)).sqrt(),
    }
}
fn value(param: &Param, scale: Scale, position: f32) -> f32 {
    let (low, high, position) = (*param.range().start(), *param.range().end(), position.clamp(0.0, 1.0));
    match scale {
        Scale::Even => low + (high - low) * position,
        Scale::Ratios => low * (high / low).powf(position),
        Scale::Squares => low + (high - low) * position * position,
    }
}
/// As a person would choose it: with two or three digits, and at most one after the point.
fn tidy(value: f32) -> f32 {
    let step = match value.abs() {
        v if v < 10.0 => 0.1,
        v if v < 100.0 => 1.0,
        v if v < 1000.0 => 5.0,
        _ => 50.0,
    };
    // whole tenths, which 0.1 itself isn't
    ((value / step).round() * step * 10.0).round() / 10.0
}
fn hertz(value: f32) -> String {
    if value < 1000.0 { format!("{value:.0} Hz") } else { format!("{:.1} kHz", value / 1000.0) }
}

impl Dial {
    fn param(self, e: &Effects) -> &Param {
        match self {
            Dial::GateThreshold => &e.gate.threshold,
            Dial::GateRange => &e.gate.range,
            Dial::GateHold => &e.gate.hold,
            Dial::GateRelease => &e.gate.release,
            Dial::Threshold => &e.compressor.threshold,
            Dial::Ratio => &e.compressor.ratio,
            Dial::Attack => &e.compressor.attack,
            Dial::Release => &e.compressor.release,
            Dial::Makeup => &e.compressor.makeup,
            Dial::Width => &e.equalizer.mid_q,
        }
    }
    fn scale(self) -> Scale {
        match self {
            Dial::GateRelease | Dial::Ratio | Dial::Attack | Dial::Release | Dial::Width => Scale::Ratios,
            Dial::GateHold => Scale::Squares,
            _ => Scale::Even,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Dial::GateThreshold | Dial::Threshold => "Threshold",
            Dial::GateRange => "Turns down by",
            Dial::GateHold => "Stays open",
            Dial::GateRelease => "Closes in",
            Dial::Ratio => "Ratio",
            Dial::Attack => "Reacts in",
            Dial::Release => "Lets go in",
            Dial::Makeup => "Louder by",
            Dial::Width => "Width",
        }
    }
    fn text(self, e: &Effects) -> String {
        let value = self.param(e).get();
        match self {
            Dial::GateHold | Dial::GateRelease | Dial::Attack | Dial::Release => format!("{} ms", tidy(value)),
            Dial::Ratio => format!("{} : 1", tidy(value)),
            Dial::Width => format!("Width {:.1}", value),
            _ => format!("{value:.0} dB"),
        }
    }
    pub fn set_position(self, e: &Effects, position: f32) {
        let param = self.param(e);
        let value = value(param, self.scale(), position);
        param.set(if self.scale() == Scale::Even { value.round() } else { tidy(value) });
    }
    /// One step of the keyboard up or down.
    fn nudge(self, e: &Effects, by: f32) {
        let param = self.param(e);
        if self.scale() == Scale::Even {
            param.set(param.get().round() + by);
            return;
        }
        // small steps can disappear in rounding
        let (before, from) = (param.get(), position(param, self.scale()));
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
    Mid,
    High,
}

/// Where a frequency is on the graph, 0 to 1, from 20 Hz to 20 kHz.
fn across(hz: f32) -> f32 {
    (hz / 20.0).log10() / 3.0
}
fn frequency(across: f32) -> f32 {
    20.0 * 1000f32.powf(across)
}
/// Where a gain is on the graph, 0 to 1, from -18 to 18 dB.
fn up(db: f32) -> f32 {
    (db + 18.0) / 36.0
}

impl Band {
    const ALL: [Band; 4] = [Band::Cut, Band::Low, Band::Mid, Band::High];

    fn name(self) -> &'static str {
        match self {
            Band::Cut => "Low cut",
            Band::Low => "Low",
            Band::Mid => "Mid",
            Band::High => "High",
        }
    }
    /// Its frequency and gain
    fn params(self, e: &Equalizer) -> (&Param, Option<&Param>) {
        match self {
            Band::Cut => (&e.cut, None),
            Band::Low => (&e.low, Some(&e.low_gain)),
            Band::Mid => (&e.mid, Some(&e.mid_gain)),
            Band::High => (&e.high, Some(&e.high_gain)),
        }
    }
    fn place(self, e: &Equalizer, rate: u32) -> [f32; 2] {
        let (hz, gain) = self.params(e);
        let db = match gain {
            Some(gain) => gain.get(),
            None if e.cutting.load(Relaxed) => e.response(hz.get(), rate as f32).clamp(-18.0, 18.0),
            None => 0.0,
        };
        [across(hz.get()), up(db)]
    }
    pub fn move_to(self, e: &Effects, x: f32, y: f32) {
        let (hz, gain) = self.params(&e.equalizer);
        hz.set(tidy(frequency(x)));
        match gain {
            Some(gain) => gain.set(((y * 36.0 - 18.0) * 2.0).round() / 2.0),
            // whoever moves it wants to hear it
            None => e.equalizer.cutting.store(true, Relaxed),
        }
    }
    fn reset(self, e: &Equalizer) {
        let (hz, gain) = self.params(e);
        hz.reset();
        gain.into_iter().for_each(Param::reset);
        if self == Band::Mid {
            e.mid_q.reset();
        }
    }
    fn text(self, e: &Equalizer) -> [String; 2] {
        let (hz, gain) = self.params(e);
        let what = match gain {
            Some(gain) => format!("{:+.1} dB", gain.get()),
            None if e.cutting.load(Relaxed) => "On".into(),
            None => "Off".into(),
        };
        [hertz(hz.get()), what]
    }
}

/// What the panel's meters show, in dB.
pub struct Shown {
    level: f32,
    reduction: f32,
}
impl Default for Shown {
    fn default() -> Self {
        Self { level: -80.0, reduction: 0.0 }
    }
}
impl Shown {
    pub fn update(&mut self, e: &Effects, fall: f32) {
        self.level = (20.0 * e.take_peak().log10()).max(self.level - fall).clamp(-80.0, 0.0);
        self.reduction = e.compressor.take_reduction().max(self.reduction - fall).clamp(0.0, MOST);
    }
}

#[derive(Clone, Copy)]
enum Effect {
    Gate,
    Equalizer,
    Compressor,
}
impl Effect {
    const ALL: [(Effect, &'static str, &'static str, &'static str); 3] = [
        (Effect::Gate, "gate", "Gate", "Gate"),
        (Effect::Equalizer, "equalizer", "EQ", "Equalizer"),
        (Effect::Compressor, "compressor", "Comp", "Compressor"),
    ];
    fn on(self, e: &Effects) -> &AtomicBool {
        match self {
            Effect::Gate => &e.gate.on,
            Effect::Equalizer => &e.equalizer.on,
            Effect::Compressor => &e.compressor.on,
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
    fn effects(&self, input: usize) -> &Effects {
        &self.controls().inputs[input].effects
    }

    /// The buttons on a strip. They show what's on, and open the panel.
    pub fn effect_buttons(&self, input: usize, name: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let buttons = Effect::ALL.map(|(effect, id, short, long)| {
            let on = effect.on(self.effects(input)).load(Relaxed);
            let (back, front) = if on { LIT } else { (BUTTON, SECONDARY) };
            let label = format!("{name}: {long}, {}. Opens the effects", if on { "on" } else { "off" });
            let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.open_menu(List::Effects(input), window, cx)
            };
            self.pressable(format!("effects-{id}-{input}"), Role::Button, label, press, cx)
                .flex_1()
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(back))
                .focus_visible(|s| s.border_color(rgb(TEXT)))
                .hover(|s| s.opacity(0.85))
                .bg(rgb(back))
                .text_color(rgb(front))
                .text_size(px(11.))
                .child(short)
        });
        div().flex().flex_none().gap(px(5.)).children(buttons)
    }

    fn change(&mut self, input: usize, cx: &mut Context<Self>, change: impl FnOnce(&Effects)) {
        change(self.effects(input));
        cx.notify();
    }

    /// Keys, scrolling and screen readers, for something that has a dial.
    fn turnable(&self, what: Stateful<Div>, input: usize, dial: Dial, cx: &mut Context<Self>) -> Stateful<Div> {
        let param = dial.param(self.effects(input));
        let (more, less) = (cx.entity().downgrade(), cx.entity().downgrade());
        what.aria_numeric_value(param.get() as f64)
            .aria_min_numeric_value(*param.range().start() as f64)
            .aria_max_numeric_value(*param.range().end() as f64)
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = more.update(cx, |this, cx| this.change(input, cx, |e| dial.nudge(e, 1.0)));
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = less.update(cx, |this, cx| this.change(input, cx, |e| dial.nudge(e, -1.0)));
            })
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                let by = match e.keystroke.key.as_str() {
                    "up" | "right" => 1.0,
                    "down" | "left" => -1.0,
                    _ => return,
                };
                this.change(input, cx, |e| dial.nudge(e, by));
                // it would go to the next one
                cx.stop_propagation();
            }))
            .on_scroll(cx.listener(move |this, e, _, cx| this.scroll(input, dial, e, cx)))
    }

    fn dial(&self, input: usize, dial: Dial, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let effects = self.effects(input);
        let at = position(dial.param(effects), dial.scale());
        let path = SIDE - 12.0;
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
            .w(px(SIDE))
            .h(px(30.))
            .cursor_pointer()
            .rounded(px(3.))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    if e.click_count == 2 {
                        this.drag = None;
                        this.change(input, cx, |e| dial.param(e).reset());
                        return;
                    }
                    let at = position(dial.param(this.effects(input)), dial.scale());
                    this.hold(Held::Dial(input, dial), e.position, [at, 0.0], [path, f32::INFINITY]);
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
                    .child(div().text_color(rgb(TEXT)).child(dial.text(effects))),
            )
            .child(bar(20., 0., SIDE, 4., TRACK))
            .child(bar(20., 0., 6. + path * at, 4., SECONDARY))
            .child(bar(16., path * at, 12., 12., KNOB));
        self.turnable(slider, input, dial, cx)
    }

    fn switch(&self, input: usize, effect: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (effect, id, _, name) = Effect::ALL[effect];
        let on = effect.on(self.effects(input)).load(Relaxed);
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.change(input, cx, |e| {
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
            .child(switch)
    }

    fn graph(&self, input: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let [width, height] = GRAPH;
        let equalizer = &self.effects(input).equalizer;
        let on = equalizer.on.load(Relaxed);
        let rate = self.layout.sound.rate as f32;
        let curve: Vec<f32> = (0..=170).map(|i| up(equalizer.response(frequency(i as f32 / 170.0), rate))).collect();
        let draw = move |bounds: Bounds<gpui::Pixels>, (), window: &mut Window, _: &mut gpui::App| {
            let mut path = PathBuilder::stroke(px(2.));
            for (i, y) in curve.iter().enumerate() {
                let (x, y) = (i as f32 / 170.0, 1.0 - y.clamp(-0.1, 1.1));
                let at = bounds.origin + point(bounds.size.width * x, bounds.size.height * y);
                if i == 0 { path.move_to(at) } else { path.line_to(at) }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(if on { TEXT } else { SECONDARY }));
            }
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
        let points = Band::ALL.map(|band| self.point(input, band, cx));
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

    fn point(&self, input: usize, band: Band, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let equalizer = &self.effects(input).equalizer;
        let [x, y] = band.place(equalizer, self.layout.sound.rate);
        let [hz, what] = band.text(equalizer);
        let off = band == Band::Cut && !equalizer.cutting.load(Relaxed);
        let colour = match band {
            _ if off => 0x5b606b,
            _ if band == self.band => PHYSICAL.0,
            _ => KNOB,
        };
        let id = format!("point-{band:?}");
        let selector = id.clone();
        // larger than it looks, to be easy to take
        let side = 20.0;
        let point = div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .role(Role::Slider)
            .aria_label(format!("{}, {hz}, {what}", band.name()))
            .focusable()
            .tab_stop(true)
            .absolute()
            .left(px(GRAPH[0] * x - side / 2.0))
            .top(px(GRAPH[1] * (1.0 - y) - side / 2.0))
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
                        this.change(input, cx, |e| band.reset(&e.equalizer));
                        return;
                    }
                    let place = band.place(&this.effects(input).equalizer, this.layout.sound.rate);
                    this.hold(Held::Point(input, band), e.position, place, GRAPH);
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                let (sideways, upwards) = match e.keystroke.key.as_str() {
                    "right" => (1.0, 0.0),
                    "left" => (-1.0, 0.0),
                    "up" => (0.0, 0.5),
                    "down" => (0.0, -0.5),
                    _ => return,
                };
                this.band = band;
                this.change(input, cx, |e| {
                    let (hz, gain) = band.params(&e.equalizer);
                    if sideways != 0.0 {
                        hz.set(tidy(hz.get() * 1.06f32.powf(sideways)));
                    } else if let Some(gain) = gain {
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
        if band != Band::Mid {
            return point;
        }
        point.on_scroll(cx.listener(move |this, e, _, cx| this.scroll(input, Dial::Width, e, cx)))
    }

    /// Turns a dial by scrolling, in whole steps.
    fn scroll(&mut self, input: usize, dial: Dial, e: &ScrollEvent, cx: &mut Context<Self>) {
        self.scrolled += f32::from(e.delta.pixel_delta(px(20.)).y) / 10.0;
        let steps = self.scrolled.trunc();
        if steps != 0.0 {
            self.scrolled -= steps;
            self.change(input, cx, |e| dial.nudge(e, steps));
        }
        cx.stop_propagation();
    }

    /// The numbers of a band. Pressed, it's marked; the low cut goes on or off.
    fn numbers(&self, input: usize, band: Band, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let effects = self.effects(input);
        let [hz, what] = band.text(&effects.equalizer);
        let cutting = effects.equalizer.cutting.load(Relaxed);
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.band = band;
            this.change(input, cx, |e| {
                if band == Band::Cut {
                    e.equalizer.cutting.fetch_xor(true, Relaxed);
                }
            });
        };
        let role = if band == Band::Cut { Role::Switch } else { Role::Button };
        let label = format!("{}, {hz}, {what}", band.name());
        let box_ = self
            .pressable(format!("band-{band:?}"), role, label, press, cx)
            .when(band == Band::Cut, |d| d.aria_toggled(if cutting { Toggled::True } else { Toggled::False }))
            .flex_1()
            .h(px(62.))
            .px(px(8.))
            .pt(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(if band == self.band { HIGHLIGHT } else { STRIP }))
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .bg(rgb(if band == self.band { HIGHLIGHT } else { STRIP }))
            .text_size(px(10.))
            .line_height(px(12.))
            .text_color(rgb(SECONDARY))
            .child(
                div()
                    .h(px(14.))
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(TEXT))
                    .child(band.name()),
            )
            .child(hz)
            .child(div().child(what));
        if band != Band::Mid {
            return box_;
        }
        self.turnable(box_.child(div().child(Dial::Width.text(effects))), input, Dial::Width, cx)
    }

    pub fn panel(&self, input: usize, name: &str, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let effects = self.effects(input);
        let gate = [Dial::GateThreshold, Dial::GateRange, Dial::GateHold, Dial::GateRelease];
        let compressor = [Dial::Threshold, Dial::Ratio, Dial::Attack, Dial::Release, Dial::Makeup];
        // on the slider's scale, so that its knob is where the mark is
        let path = SIDE - 12.0;
        let level = (self.shown.level + 80.0) / 80.0;
        let mark = position(&effects.gate.threshold, Scale::Even);
        let level = div()
            .relative()
            .flex_none()
            .h(px(12.))
            .child(bar(3., 0., SIDE, 6., TRACK))
            .children((level > 0.0).then(|| bar(3., 0., 6. + path * level, 6., METER[0])))
            .child(bar(0., 5. + path * mark, 2., 12., TEXT));
        let reduction = SIDE * self.shown.reduction / MOST;
        let reduction = div().relative().flex_none().h(px(12.)).child(bar(3., 0., SIDE, 6., TRACK)).child(bar(
            3.,
            SIDE - reduction,
            reduction,
            6.,
            METER[1],
        ));
        let side = |head: AnyElement, meter: Div, dials: Vec<AnyElement>| {
            div()
                .flex_none()
                .w(px(SIDE))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(head)
                .child(div().h(px(18.)).pt(px(3.)).child(meter))
                .children(dials)
        };
        let reset = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.change(input, cx, Effects::reset);
        };
        let link = |button: Stateful<Div>| {
            button
                .rounded(px(3.))
                .text_size(px(11.))
                .text_color(rgb(SECONDARY))
                .hover(|s| s.text_color(rgb(TEXT)))
                .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
        };
        let title = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .text_size(px(13.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(format!("Effects of {name}")),
            )
            .child(link(self.pressable("effects-reset".into(), Role::Button, "Reset".into(), reset, cx)).child("Reset"))
            .child(
                link(self.pressable("effects-close".into(), Role::Button, "Close".into(), Self::close_menu, cx))
                    .p(px(3.))
                    .child(icon(9., SECONDARY, CROSS)),
            );
        let numbers = Band::ALL.map(|band| self.numbers(input, band, cx));
        let columns = div()
            .flex()
            .gap(px(24.))
            .child(side(
                self.switch(input, 0, cx).into_any_element(),
                level,
                gate.map(|d| self.dial(input, d, cx).into_any_element()).into(),
            ))
            .child(
                div()
                    .flex_none()
                    .w(px(GRAPH[0]))
                    .flex()
                    .flex_col()
                    .child(self.switch(input, 1, cx))
                    .child(div().mt(px(12.)).child(self.graph(input, cx)))
                    .child(div().mt(px(10.)).flex().gap(px(8.)).children(numbers)),
            )
            .child(side(
                self.switch(input, 2, cx).into_any_element(),
                reduction,
                compressor.map(|d| self.dial(input, d, cx).into_any_element()).into(),
            ));
        let panel = div()
            .id("effects")
            .role(Role::Dialog)
            .aria_label(format!("Effects of {name}"))
            .track_focus(focus)
            .tab_stop(true)
            .occlude()
            .w(px(782.))
            .h(px(300.))
            .p(px(16.))
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .shadow_lg()
            .bg(rgb(POPUP))
            .text_color(rgb(TEXT))
            .child(title)
            .child(columns);
        deferred(anchored().snap_to_window_with_margin(px(8.)).child(panel)).with_priority(2).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIALS: [Dial; 10] = [
        Dial::GateThreshold,
        Dial::GateRange,
        Dial::GateHold,
        Dial::GateRelease,
        Dial::Threshold,
        Dial::Ratio,
        Dial::Attack,
        Dial::Release,
        Dial::Makeup,
        Dial::Width,
    ];

    #[test]
    fn dials_reach_all_values_with_the_mouse_and_the_keyboard() {
        for dial in DIALS {
            let effects = Effects::default();
            let param = dial.param(&effects);
            let (low, high) = (*param.range().start(), *param.range().end());
            let usual = param.get();
            let at = position(param, dial.scale());
            dial.set_position(&effects, at);
            assert_eq!(param.get(), usual, "{dial:?} moves by itself");
            dial.set_position(&effects, -3.0);
            assert_eq!((param.get(), position(param, dial.scale())), (low, 0.0));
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
    fn numbers_are_tidy() {
        assert_eq!([0.123, 9.96, 47.4, 152.0, 2512.0].map(tidy), [0.1, 10.0, 47.0, 150.0, 2500.0]);
        assert_eq!([80.0, 999.0, 2500.0].map(hertz), ["80 Hz", "999 Hz", "2.5 kHz"]);
        assert!((frequency(across(440.0)) - 440.0).abs() < 0.1);
    }
}

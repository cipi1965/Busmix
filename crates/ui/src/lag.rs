//! How much later a bus plays, as a whole and each of its channels: a tab of its options, from the design (FigCraft,
//! "Delay and loudness").

use crate::channels::speakers;
use crate::effects::{bar, drawn_switch, tidy};
use crate::field::{Ended, Field};
use crate::look::*;
use crate::mixer::{Held, Mixer};
use crate::options::{EDGE, link};
use busmix_io::engine::{Lag, Param};
use gpui::{
    AccessibleAction, AnyElement, Context, Div, Entity, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, Role, SharedString, Window, div, prelude::*, px, relative, rgb,
};
use std::sync::atomic::Ordering::Relaxed;

/// How far sound gets in a millisecond at 20 °C, in metres
const SPEED: f32 = 0.343;
/// The width of the column for the whole bus
const WHOLE: f32 = 320.0;
/// What's beside the slider of a channel in the window: margins, the other column, its name and the numbers
const BESIDE: f32 = 384.0 + 40.0 + 176.0 + EDGE;
const KNOB_WIDTH: f32 = 12.0;

/// What's delayed
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Late {
    All,
    Channel(usize),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Unit {
    Milliseconds,
    Metres,
}

/// A number that's being typed, of a bus
pub type Typing = ((usize, Late, Unit), Entity<Field>);

impl Late {
    fn param(self, lag: &Lag) -> &Param {
        match self {
            Late::All => &lag.all,
            Late::Channel(c) => &lag.channels[c],
        }
    }
    fn position(self, lag: &Lag) -> f32 {
        let param = self.param(lag);
        let part = param.get() / param.range().end();
        // most need little of what the whole bus can have
        if self == Late::All { part.sqrt() } else { part }
    }
    pub fn set_position(self, lag: &Lag, position: f32) {
        let (param, position) = (self.param(lag), position.clamp(0.0, 1.0));
        let part = if self == Late::All { position * position } else { position };
        param.set(tidy(part * param.range().end()));
    }
    fn nudge(self, lag: &Lag, by: f32) {
        let param = self.param(lag);
        param.set(((param.get() + by) * 10.0).round() / 10.0);
    }
    /// For element IDs
    fn key(self) -> String {
        match self {
            Late::All => "all".into(),
            Late::Channel(c) => c.to_string(),
        }
    }
}

impl Unit {
    fn text(self, ms: f32) -> String {
        let (value, unit) = match self {
            Unit::Milliseconds => (ms, "ms"),
            Unit::Metres => (ms * SPEED, "m"),
        };
        if ms == 0.0 { format!("0 {unit}") } else { format!("{value:.1} {unit}") }
    }
    /// What was typed, in milliseconds. It can have the other unit behind it.
    fn read(self, text: &str) -> Option<f32> {
        let text = text.trim().to_lowercase().replace(',', ".");
        let (number, unit) = match (text.strip_suffix("ms"), text.strip_suffix('m')) {
            (Some(number), _) => (number, Unit::Milliseconds),
            (_, Some(number)) => (number, Unit::Metres),
            _ => (text.as_str(), self),
        };
        let value = number.trim().parse::<f32>().ok().filter(|v| v.is_finite())?;
        let ms = if unit == Unit::Metres { value / SPEED } else { value };
        Some((ms * 10.0).round() / 10.0)
    }
}

fn title(text: &'static str) -> Div {
    div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(text)
}
fn note(text: &'static str) -> Div {
    div().text_size(px(11.)).line_height(px(13.)).text_color(rgb(SECONDARY)).child(text)
}

impl Mixer {
    pub fn lag(&self, bus: usize) -> &Lag {
        &self.controls().buses[bus].lag
    }

    fn type_late(&mut self, what: (usize, Late, Unit), window: &mut Window, cx: &mut Context<Self>) {
        let (bus, late, unit) = what;
        let text = unit.text(late.param(self.lag(bus)).get());
        let field = cx.new(|cx| Field::new(&text, "Delay", window, cx));
        cx.subscribe_in(&field, window, move |this, field, ended, window, cx| {
            if let Ended::With(new) = ended
                && *new != text
                && let Some(ms) = unit.read(new)
            {
                late.param(this.lag(bus)).set(ms);
            }
            // another one may have been started by the click that ended this one
            if this.typing_late.as_ref().is_some_and(|(_, now)| now == field) {
                let had_keyboard = field.read(cx).is_focused(window);
                this.typing_late = None;
                if had_keyboard {
                    window.focus(&this.options_focus, cx);
                }
            }
            cx.notify();
        })
        .detach();
        self.typing_late = Some((what, field));
        cx.notify();
    }

    fn late_number(&self, bus: usize, late: Late, unit: Unit, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let what = (bus, late, unit);
        let place = div().flex_none().w(px(width)).h(px(24.)).text_size(px(11.));
        if let Some((_, field)) = self.typing_late.as_ref().filter(|(now, _)| *now == what) {
            return place.child(field.clone()).into_any_element();
        }
        let ms = late.param(self.lag(bus)).get();
        let (id, name) = match unit {
            Unit::Milliseconds => ("ms", "Delay in milliseconds"),
            Unit::Metres => ("metres", "Delay in metres"),
        };
        let shown = unit.text(ms);
        let label = format!("{name}: {shown}. Changes it");
        let press =
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| this.type_late(what, window, cx);
        let button = self.pressable(format!("late-{}-{id}", late.key()), Role::Button, label, press, cx);
        let button = button
            .cursor_text()
            .size_full()
            .px(px(7.))
            .flex()
            .items_center()
            .justify_end()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(WINDOW))
            .hover(|s| s.border_color(rgb(POPUP_BORDER)))
            .focus_visible(|s| s.border_color(rgb(PHYSICAL.0)))
            .bg(rgb(WINDOW))
            .text_color(rgb(if ms == 0.0 { SECONDARY } else { TEXT }))
            .child(shown);
        place.child(button).into_any_element()
    }

    fn late_slider(
        &self,
        bus: usize,
        late: Late,
        name: &str,
        width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (param, at, path) = (late.param(self.lag(bus)), late.position(self.lag(bus)), width - KNOB_WIDTH);
        let id = format!("late-{}", late.key());
        let selector = id.clone();
        let (more, less) = (cx.entity().downgrade(), cx.entity().downgrade());
        let nudge = move |this: &mut Self, by: f32, cx: &mut Context<Self>| {
            this.touch_key();
            late.nudge(this.lag(bus), by);
            cx.notify();
        };
        div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .role(Role::Slider)
            .aria_label(format!("{name}, delay {}", Unit::Milliseconds.text(param.get())))
            .aria_numeric_value(param.get() as f64)
            .aria_min_numeric_value(0.0)
            .aria_max_numeric_value(*param.range().end() as f64)
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = more.update(cx, |this, cx| nudge(this, 1.0, cx));
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = less.update(cx, |this, cx| nudge(this, -1.0, cx));
            })
            .focusable()
            .tab_stop(true)
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(16.))
            .cursor_pointer()
            .rounded(px(3.))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                let by = match e.keystroke.key.as_str() {
                    "up" | "right" => 0.1,
                    "down" | "left" => -0.1,
                    _ => return,
                };
                nudge(this, by, cx);
                // it would go to the next one
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    if e.click_count == 2 {
                        this.drag = None;
                        late.param(this.lag(bus)).reset();
                    } else {
                        let at = late.position(this.lag(bus));
                        this.hold(Held::Late(bus, late), e.position, [at, 0.0], [path, f32::INFINITY]);
                    }
                    cx.notify();
                }),
            )
            .child(bar(6., 0., width, 4., TRACK))
            .child(bar(6., 0., path * at + KNOB_WIDTH / 2.0, 4., SECONDARY))
            .child(bar(2., path * at, KNOB_WIDTH, KNOB_WIDTH, KNOB))
    }

    pub fn lag_panel(&self, bus: usize, cx: &mut Context<Self>) -> (Option<AnyElement>, AnyElement) {
        let on = self.lag(bus).on.load(Relaxed);
        let reset = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.lag(bus).reset();
            this.session.set_delayed(bus, false);
            cx.notify();
        };
        let reset = link(self.pressable("late-reset".into(), Role::Button, "Reset".into(), reset, cx)).child("Reset");
        let switch = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.session.set_delayed(bus, !this.lag(bus).on.load(Relaxed));
            cx.notify();
        };
        let switch = self.pressable("late-switch".into(), Role::Switch, "Delay".into(), switch, cx);
        let numbers = |late: Late, width: f32, cx: &mut Context<Self>| {
            [Unit::Milliseconds, Unit::Metres].map(|unit| self.late_number(bus, late, unit, width, cx))
        };
        let head = title("Delay").h(px(18.)).flex().items_center().justify_between().child(drawn_switch(switch, on));
        let whole =
            div().h(px(24.)).flex().items_center().gap(px(8.)).child(note("Whole bus").flex_1()).children(numbers(
                Late::All,
                80.0,
                cx,
            ));
        let whole = div()
            .flex_none()
            .w(px(WHOLE))
            .flex()
            .flex_col()
            .child(head.text_color(rgb(if on { TEXT } else { SECONDARY })))
            .child(whole.mt(px(12.)))
            .child(div().mt(px(10.)).child(self.late_slider(bus, Late::All, "Whole bus", WHOLE, cx)))
            .child(
                note(
                    "Sound travels about 1 m in 3 ms. Measure from the speaker people hear first to this one, and \
                     type the metres.",
                )
                .mt(px(16.)),
            )
            .child(note("Other buses and recorders get the sound without this delay.").mt(px(14.)));
        let channels = self.layout.channels(busmix_io::Strip::Bus(bus));
        let width = (f32::from(self.options_size.width) - BESIDE).max(120.0);
        // with only left and right, numbers are what's on the amplifier
        let names = if channels > 2 { speakers(channels) } else { &[] };
        let rows = (0..channels).map(|c| {
            let name = names.get(c).map_or_else(|| (c + 1).to_string(), |name| (*name).to_owned());
            let label = div().flex_none().w(px(40.)).text_size(px(11.)).text_color(rgb(SECONDARY)).child(name.clone());
            div()
                .flex_none()
                .h(px(24.))
                .flex()
                .items_center()
                .child(label)
                .child(self.late_slider(bus, Late::Channel(c), &format!("Channel {name}"), width, cx))
                .child(div().w(px(20.)))
                .child(div().flex().gap(px(8.)).children(numbers(Late::Channel(c), 74.0, cx)))
        });
        let rows: Vec<_> = rows.collect();
        let single = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(title("More for single channels").h(px(18.)).flex().items_center())
            .child(div().mt(px(12.)).flex().flex_col().gap(px(8.)).children(rows));
        let line = div().flex_none().mx(px(23.5)).w(px(1.)).min_h(relative(1.)).bg(rgb(LINE));
        let panel = div().id("late").size_full().overflow_y_scroll().px(px(EDGE)).pb(px(EDGE));
        let panel = panel.child(div().min_h_full().flex().child(whole).child(line).child(single));
        (Some(reset.into_any_element()), panel.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_are_read_as_typed() {
        let (ms, m) = (Unit::Milliseconds, Unit::Metres);
        for (unit, text, wanted) in [
            (ms, "40", Some(40.0)),
            (ms, " 12,34 ms", Some(12.3)),
            (ms, "12 m", Some(35.0)),
            (m, "12", Some(35.0)),
            (m, "12.0 M", Some(35.0)),
            (m, "40 ms", Some(40.0)),
            (ms, "", None),
            (ms, "late", None),
            (m, "inf", None),
        ] {
            assert_eq!(unit.read(text), wanted, "{text:?}");
        }
        assert_eq!((ms.text(35.0), m.text(35.0), m.text(0.0)), ("35.0 ms".into(), "12.0 m".into(), "0 m".into()));
    }

    #[test]
    fn sliders_go_all_the_way() {
        let lag = Lag::default();
        for (late, most) in [(Late::All, 1000.0), (Late::Channel(3), 100.0)] {
            for (position, ms) in [(0.0, 0.0), (1.0, most), (1.5, most), (-1.0, 0.0)] {
                late.set_position(&lag, position);
                assert_eq!(late.param(&lag).get(), ms);
            }
            late.set_position(&lag, 0.5);
            assert!((late.position(&lag) - 0.5).abs() < 0.01);
            late.param(&lag).set(0.0);
            late.nudge(&lag, 0.1);
            late.nudge(&lag, 0.1);
            assert_eq!(late.param(&lag).get(), 0.2);
        }
    }
}

//! Typing the value of a fader or a slider after a right click, in place of the number it shows, from the design
//! (FigCraft, "Typing values").

use crate::effects::Dial;
use crate::field::{Ended, Field};
use crate::lag::{Late, Unit};
use crate::mixer::{Fader, Mixer};
use crate::steps::CLICK;
use busmix_io::Strip;
use busmix_io::engine::Level;
use gpui::{AnyElement, Context, Div, Entity, FocusHandle, MouseButton, MouseDownEvent, Window, div, prelude::*, px};

/// What can be typed
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Value {
    Fader(Fader),
    /// A setting of a strip's effects
    Dial(Strip, Dial),
    /// How much later a bus plays, or one of its channels
    Late(usize, Late, Unit),
    /// How much of the middle the centre gets, on the way from a strip to a bus
    Centre(Fader, usize),
}

pub struct Typing {
    value: Value,
    /// What it was, as text
    was: String,
    field: Entity<Field>,
}

/// A number, and what's behind it in small letters without spaces. A comma works like a point.
pub fn number(text: &str) -> Option<(f32, String)> {
    let text: String = text.to_lowercase().replace(',', ".").replace('−', "-").split_whitespace().collect();
    let end = text.find(|c: char| !(c.is_ascii_digit() || "+-.".contains(c))).unwrap_or(text.len());
    let (number, unit) = text.split_at(end);
    Some((number.parse().ok()?, unit.into()))
}

/// A level as it was typed, in dB
fn decibels(text: &str) -> Option<f32> {
    if matches!(text.trim().to_lowercase().as_str(), "off" | "-inf" | "-∞" | "−∞") {
        return Some(Level::MIN_DB);
    }
    let (db, unit) = number(text)?;
    matches!(unit.as_str(), "" | "db").then_some((db * 10.0).round() / 10.0)
}
pub fn level_text(db: f32) -> String {
    if db <= Level::MIN_DB { "Off".into() } else { format!("{db:+.1} dB") }
}

impl Mixer {
    fn value_text(&self, value: Value) -> String {
        match value {
            Value::Fader(fader) => level_text(fader.level(self.controls()).db()),
            Value::Dial(strip, dial) => dial.short(strip.effects(self.controls())),
            Value::Late(bus, late, unit) => unit.text(late.param(self.lag(bus)).get()),
            Value::Centre(from, to) => format!("{}%", from.routes(self.controls()).map_or(0, |r| r.centre(to))),
        }
    }

    /// Sets what was typed. What can't be read changes nothing.
    fn set_typed(&mut self, value: Value, was: &str, text: &str, cx: &mut Context<Self>) {
        if text == was {
            return;
        }
        // a step of its own, also when a click on something else ended it
        self.touch(true, CLICK);
        match value {
            Value::Fader(fader) => {
                if let Some(db) = decibels(text) {
                    fader.level(self.controls()).set_db(db);
                }
            }
            Value::Dial(strip, dial) => dial.set_text(strip.effects(self.controls()), text),
            Value::Late(bus, late, unit) => {
                if let Some(ms) = unit.read(text) {
                    late.param(self.lag(bus)).set(ms);
                }
            }
            Value::Centre(from, to) => {
                if let Some((percent, unit)) = number(text)
                    && matches!(unit.as_str(), "" | "%")
                {
                    self.set_centre(from, to, percent, cx);
                }
            }
        }
        self.touch(true, CLICK);
        cx.notify();
    }

    /// Ends what's being typed as a click elsewhere does.
    pub fn finish_typing(&mut self, cx: &mut Context<Self>) {
        if let Some(Typing { value, was, field }) = self.typing.take() {
            let text = field.read(cx).text().trim().to_owned();
            self.set_typed(value, &was, &text, cx);
        }
    }

    /// Where Tab goes from there
    fn next_value(&self, value: Value, back: bool) -> Option<Value> {
        let all: Vec<Value> = match value {
            Value::Dial(strip, _) => self.dials(strip).into_iter().map(|d| Value::Dial(strip, d)).collect(),
            Value::Late(bus, ..) => {
                let channels = self.layout.channels(Strip::Bus(bus));
                let channels = (0..if channels > 1 { channels } else { 0 }).map(Late::Channel);
                let units = |late| [Unit::Milliseconds, Unit::Metres].map(|unit| Value::Late(bus, late, unit));
                [Late::All].into_iter().chain(channels).flat_map(units).collect()
            }
            Value::Fader(Fader::Send(s) | Fader::Return(s)) => {
                vec![Value::Fader(Fader::Send(s)), Value::Fader(Fader::Return(s))]
            }
            _ => vec![],
        };
        let at = all.iter().position(|v| *v == value)?;
        all.get(if back { at.checked_sub(1)? } else { at + 1 }).copied()
    }

    pub fn type_value(&mut self, value: Value, window: &mut Window, cx: &mut Context<Self>) {
        let before = window.focused(cx);
        self.start_typing(value, before, window, cx);
    }
    /// `before` gets the keyboard back.
    fn start_typing(&mut self, value: Value, before: Option<FocusHandle>, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_typing(cx);
        self.drag = None;
        let was = self.value_text(value);
        let field = cx.new(|cx| Field::new(&was, "Value", window, cx));
        let old = was.clone();
        cx.subscribe_in(&field, window, move |this, field, ended, window, cx| {
            // another one may have been started, which ended this one
            if this.typing.as_ref().is_none_or(|t| t.field != *field) {
                return;
            }
            this.typing = None;
            if let Ended::With(new) = ended {
                this.set_typed(value, &old, new, cx);
            }
            let next = field.read(cx).left_back().and_then(|back| this.next_value(value, back));
            if let Some(next) = next {
                this.start_typing(next, before.clone(), window, cx);
            } else if field.read(cx).is_focused(window) {
                let usual = if this.has_options(window) { &this.options_focus } else { &this.focus };
                window.focus(&before.clone().unwrap_or(usual.clone()), cx);
            }
            cx.notify();
        })
        .detach();
        self.typing = Some(Typing { value, was, field });
        cx.notify();
    }

    pub fn typed_field(&self, value: Value) -> Option<Entity<Field>> {
        self.typing.as_ref().filter(|t| t.value == value).map(|t| t.field.clone())
    }

    /// What a right click on something with a value does
    pub fn typing_click(
        value: Value,
        cx: &mut Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
            // what was clicked would take the keyboard from the field
            window.prevent_default();
            cx.stop_propagation();
            this.type_value(value, window, cx);
        })
    }

    /// The number beside a slider, or the field while it's typed. That's larger, but takes no more room.
    pub fn typed_number(&self, value: Value, shown: String, right: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(field) = self.typed_field(value) else {
            return div()
                .on_mouse_down(MouseButton::Right, Self::typing_click(value, cx))
                .child(shown)
                .into_any_element();
        };
        let field = over(field, -4.0).when(!right, |d| d.left(px(-6.)));
        div().relative().w(px(FIELD)).h(px(14.)).child(field).into_any_element()
    }
}

const FIELD: f32 = 72.0;
/// A field that's over what's there
pub fn over(field: Entity<Field>, top: f32) -> Div {
    div().absolute().top(px(top)).w(px(FIELD)).child(field)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_read_as_typed() {
        for (text, wanted) in [
            ("-12", Some(-12.0)),
            ("-12,34 dB", Some(-12.3)),
            (" +3.5db ", Some(3.5)),
            ("−6", Some(-6.0)),
            ("Off", Some(Level::MIN_DB)),
            ("-inf", Some(Level::MIN_DB)),
            ("", None),
            ("loud", None),
            ("3 ms", None),
            ("1-2", None),
        ] {
            assert_eq!(decibels(text), wanted, "{text:?}");
        }
    }
}

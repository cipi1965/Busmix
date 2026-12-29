//! The panel of a strip's insert, from the design (FigCraft, "Insert").

use crate::effects::{bar, drawn_switch};
use crate::look::*;
use crate::mixer::{Fader, List, Mixer, position};
use crate::plugins::{line, milliseconds, small};
use busmix_io::engine::{Delay, Level};
use busmix_io::{DetourPlace, SlotStatus, Strip};
use gpui::{AnyElement, Context, Div, FocusHandle, Role, Toggled, Window, div, prelude::*, px, rgb};
use std::sync::atomic::Ordering::Relaxed;

const WIDTH: f32 = 360.0;
/// What's between its margins
const INNER: f32 = 328.0;
const KNOB_WIDTH: f32 = 12.0;

fn text(size: f32, colour: u32) -> Div {
    div().text_size(px(size)).text_color(rgb(colour))
}

impl Mixer {
    fn detour(&self, strip: Strip) -> DetourPlace {
        self.layout.detour(strip).cloned().unwrap_or_default()
    }
    /// How an end of an insert is, if it's connected to anything.
    pub fn end_status(&self, end: Fader) -> Option<&SlotStatus> {
        let slot = match end {
            Fader::Send(s) => &self.status.sends[s.place()],
            Fader::Return(s) => &self.status.returns[s.place()],
            _ => return None,
        };
        (!slot.unused).then_some(slot)
    }
    fn end_problem(&self, end: Fader) -> Option<&String> {
        self.end_status(end).and_then(|s| s.problem.as_ref())
    }

    /// The button on a strip: whether its insert is on, and works.
    pub fn insert_button(&self, fader: Fader, name: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let strip = fader.strip()?;
        let on = strip.detour(self.controls()).on.load(Relaxed) && !self.detour(strip).is_empty();
        let wrong = [Fader::Send(strip), Fader::Return(strip)].into_iter().any(|e| self.end_problem(e).is_some());
        let (colours, more) = match () {
            _ if self.layout.channels(strip) > 2 => ((BUTTON, OFF), ", only with 2 channels"),
            _ if on && wrong => (SOLOED, ", on, needs a look"),
            _ if on => (LIT, ", on"),
            _ => ((BUTTON, SECONDARY), ""),
        };
        let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(List::Insert(strip), window, cx)
        };
        let label = format!("{name}: insert{more}");
        Some(
            self.panel_button(format!("insert-{}", fader.key()), "Insert", label, colours, press, cx)
                .into_any_element(),
        )
    }

    /// From a list of an insert back to its panel. False if none is open.
    pub fn leave_end(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(List::End(Fader::Send(s) | Fader::Return(s)) | List::Channels(Fader::Send(s) | Fader::Return(s))) =
            self.menu.as_ref().map(|m| m.list)
        else {
            return false;
        };
        self.open_menu(List::Insert(s), window, cx);
        true
    }

    /// Connects an end of an insert to a device, or to nothing.
    pub fn connect_end(&mut self, end: Fader, device: Option<String>) -> busmix_io::Result<()> {
        let (Fader::Send(strip) | Fader::Return(strip)) = end else { return Ok(()) };
        let mut place = self.session.layout().detour(strip).cloned().ok_or("the strip is gone")?;
        let (now, channels) = match end {
            Fader::Send(_) => (&mut place.output, &mut place.outputs),
            _ => (&mut place.input, &mut place.inputs),
        };
        if *now != device {
            // another one has other channels
            channels.clear();
        }
        *now = device;
        self.session.set_detour(strip, place)
    }

    pub fn set_end_channels(&self, end: Fader, channels: &[usize]) -> busmix_io::Result<()> {
        let (Fader::Send(strip) | Fader::Return(strip)) = end else { return Ok(()) };
        let mut place = self.session.layout().detour(strip).cloned().ok_or("the strip is gone")?;
        *(if matches!(end, Fader::Send(_)) { &mut place.outputs } else { &mut place.inputs }) = channels.into();
        self.session.set_detour(strip, place)
    }

    /// Two that exclude each other, with their IDs and texts.
    fn either(
        &self,
        both: [(&'static str, &'static str); 2],
        second: bool,
        (width, height, size): (f32, f32, f32),
        choose: impl Fn(&mut Self, bool) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let one = |(at, (id, name)): (usize, (&'static str, &'static str))| {
            let (is, choose) = (at == 1, choose.clone());
            let on = is == second;
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                choose(this, is);
                cx.notify();
            };
            self.pressable(id.into(), Role::RadioButton, name.into(), press, cx)
                .aria_toggled(if on { Toggled::True } else { Toggled::False })
                .w(px(width / 2.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(|s| s.border_color(rgb(PHYSICAL.0)))
                .when(on, |d| d.bg(rgb(LIT.0)))
                .text_size(px(size))
                .text_color(rgb(if on { LIT.1 } else { SECONDARY }))
                .child(name)
        };
        let both: Vec<_> = both.into_iter().enumerate().map(one).collect();
        div().flex_none().w(px(width)).h(px(height)).flex().rounded(px(5.)).bg(rgb(0x22252a)).children(both)
    }

    /// One end: what it's connected to, and its level.
    fn end(&self, end: Fader, strip: Strip, name: &str, cx: &mut Context<Self>) -> AnyElement {
        let place = self.detour(strip);
        let back = matches!(end, Fader::Return(_));
        let controls = strip.detour(self.controls());
        let title = if back { "Comes back from" } else { "Goes out to" };
        let title = match self.end_problem(end) {
            Some(problem) => {
                let then = match () {
                    _ if !back || !controls.on.load(Relaxed) => "",
                    _ if controls.silent.load(Relaxed) => ", so it's silent",
                    _ => ", so the sound stays dry",
                };
                text(11., SOLOED.0).child(format!("{title}: {problem}{then}"))
            }
            None => text(11., SECONDARY).child(title),
        };
        let device = if back { &place.input } else { &place.output };
        let row = div().h(px(22.)).flex().items_center().gap(px(8.));
        let row = if place.daw {
            let seen = if back { "An output in your DAW" } else { "An input in your DAW" };
            let what = div().flex_1().min_w_0().truncate().font_weight(gpui::FontWeight::MEDIUM);
            row.child(what.child(format!("{name} {}", if back { "return" } else { "send" })))
                .child(text(11., SECONDARY).flex_none().child(seen))
        } else {
            let known = self.end_status(end).map(|s| s.name.clone()).filter(|n| !n.is_empty());
            let shown = device.as_ref().map(|d| known.unwrap_or_else(|| d.clone()));
            let colour = if shown.is_some() { TEXT } else { SECONDARY };
            let shown = shown.unwrap_or_else(|| "Choose a device".into());
            let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.open_menu(List::End(end), window, cx)
            };
            let label = format!("{}: {shown}. Choose another", if back { "Comes back from" } else { "Goes out to" });
            let button = self
                .pressable(format!("device-{}", end.key()), Role::Button, label, press, cx)
                .min_w_0()
                .ml(px(-4.))
                .px(px(4.))
                .rounded(px(3.))
                .hover(|s| s.bg(rgb(HIGHLIGHT)))
                .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(colour))
                .child(div().truncate().child(shown));
            row.child(div().flex_1().min_w_0().flex().child(button)).children(self.channel_chip(end, cx))
        };
        let db = end.level(self.controls()).db();
        let value = if db <= Level::MIN_DB { "Off".to_owned() } else { format!("{db:+.1} dB") };
        let what = if back { "Return level" } else { "Send level" };
        let level = div().h(px(18.)).flex().items_center().justify_between();
        let level = level.child(text(11., SECONDARY).child(what)).child(text(11., TEXT).child(value));
        let peak = self.ends[back as usize];
        // the loudest is drawn first, and what's below it over that
        let steps = [(Level::MAX_DB, METER[2]), (-3.0, METER[1]), (-18.0, METER[0])];
        let peaks =
            steps.map(|(most, colour)| bar(6., 0., INNER * position(peak.min(most)), 4., colour).rounded(px(2.)));
        let path = INNER - KNOB_WIDTH;
        let slider = self
            .slider(end, &format!("{name} {}", what.to_lowercase()), path, false, cx)
            .w(px(INNER))
            .h(px(16.))
            .child(bar(6., 0., INNER, 4., TRACK).rounded(px(2.)))
            .children(peaks)
            .child(bar(2., path * position(db), KNOB_WIDTH, KNOB_WIDTH, KNOB));
        div()
            .px(px(15.))
            .pb(px(12.))
            .child(title.h(px(16.)).truncate())
            .child(row)
            .child(level)
            .child(slider)
            .into_any_element()
    }

    pub fn insert_panel(&self, strip: Strip, name: &str, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let title = format!("Insert of {name}");
        if self.layout.channels(strip) > 2 {
            let words = "An insert works on strips with 2 channels, and this one has more. It rests until then.";
            let words = text(11., SECONDARY).w(px(WIDTH)).px(px(15.)).pb(px(14.)).line_height(px(13.)).child(words);
            return self.channel_frame("insert", title, focus, None, vec![words.into_any_element()], cx);
        }
        let controls = strip.detour(self.controls());
        let (place, on, silent) = (self.detour(strip), controls.on.load(Relaxed), controls.silent.load(Relaxed));
        let turn = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            strip.detour(this.controls()).on.store(!on, Relaxed);
            cx.notify();
        };
        let switch = drawn_switch(self.pressable("insert-on".into(), Role::Switch, title.clone(), turn, cx), on);
        let through = move |this: &mut Self, daw: bool| {
            let place = DetourPlace { daw, ..this.session.layout().detour(strip).cloned().unwrap_or_default() };
            this.problem = this.session.set_detour(strip, place).err();
        };
        let ways = [("insert-device", "Audio device"), ("insert-daw", "DAW")];
        let ways = self.either(ways, place.daw, (INNER, 24., 11.), through, cx);
        let fall_back = move |this: &mut Self, silent: bool| {
            strip.detour(this.controls()).silent.store(silent, Relaxed);
        };
        let without = [("insert-dry", "Dry sound"), ("insert-silent", "Silence")];
        let without = self.either(without, silent, (156., 20., 10.), fall_back, cx);

        let works = |end| self.end_status(end).is_some_and(|s| s.problem.is_none());
        let able = works(Fader::Send(strip)) && works(Fader::Return(strip)) && controls.delay() != Delay::Measuring;
        let delay = match controls.delay() {
            Delay::Unknown => "Delay not measured yet".into(),
            Delay::Measuring => "Measuring...".into(),
            Delay::Lost => "The click didn't come back".into(),
            Delay::Frames(frames) => {
                format!("Adds {} ms of delay", milliseconds(frames as f64 / self.layout.sound.rate as f64 * 1e3))
            }
        };
        let measure = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            if able {
                strip.detour(this.controls()).measure();
                cx.notify();
            }
        };
        let label = "Measure the delay with a click".into();
        let measure = small(self.pressable("insert-measure".into(), Role::Button, label, measure, cx), "Measure");
        let foot = |height: f32| div().h(px(height)).px(px(15.)).flex().items_center().justify_between();
        let content = div()
            .w(px(WIDTH - 2.))
            .child(div().px(px(15.)).pt(px(4.)).pb(px(12.)).child(ways))
            .child(self.end(Fader::Send(strip), strip, name, cx))
            .child(self.end(Fader::Return(strip), strip, name, cx))
            .child(line())
            .child(foot(41.).child(text(11., SECONDARY).child("If nothing comes back")).child(without))
            .child(line())
            .child(foot(45.).child(text(11., SECONDARY).child(delay)).child(measure.when(!able, |d| d.opacity(0.4))));
        self.channel_frame(
            "insert",
            title,
            focus,
            Some(switch.into_any_element()),
            vec![content.into_any_element()],
            cx,
        )
    }
}

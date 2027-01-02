//! How the window looks: sections of strips, and the lists over them.

use crate::choices::{self, Act, Row};
use crate::effects::MOST;
use crate::hearing::{self, HEARS};
use crate::look::*;
use crate::mixer::{Fader, Held, List, Menu, Mixer, is_waiting, position, route_position};
use crate::order::Kind;
use crate::output;
use crate::typing::{Value, level_text, over};
use busmix_io::engine::Level;
use busmix_io::{From, Goes, SourcePlace, Strip, fader_position};
use gpui::{
    AccessibleAction, Anchor, AnyElement, Background, Bounds, ClickEvent, Context, DispatchPhase, Div, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Render, Rgba, Role,
    ScrollEvent, SharedString, Stateful, Toggled, Window, anchored, canvas, deferred, div, fill, linear_color_stop,
    linear_gradient, point, prelude::*, px, rgb, size,
};
use std::sync::atomic::Ordering::Relaxed;

/// Lines through points of a square of this size.
pub fn icon(side: f32, colour: u32, lines: &'static [&'static [(f32, f32)]]) -> impl IntoElement {
    let draw = move |bounds: Bounds<gpui::Pixels>, (), window: &mut Window, _: &mut gpui::App| {
        for line in lines {
            let mut path = PathBuilder::stroke(px(1.5));
            for (i, (x, y)) in line.iter().enumerate() {
                let at = bounds.origin + point(px(x * side), px(y * side));
                if i == 0 { path.move_to(at) } else { path.line_to(at) }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(colour));
            }
        }
    };
    canvas(|_, _, _| (), draw).size(px(side)).flex_none()
}
pub const DOWN: &[&[(f32, f32)]] = &[&[(0.1, 0.3), (0.5, 0.7), (0.9, 0.3)]];
pub const PLUS: &[&[(f32, f32)]] = &[&[(0.5, 0.0), (0.5, 1.0)], &[(0.0, 0.5), (1.0, 0.5)]];
pub const TICK: &[&[(f32, f32)]] = &[&[(0.1, 0.55), (0.4, 0.85), (0.9, 0.2)]];

pub const BACK: &[&[(f32, f32)]] = &[&[(0.7, 0.0), (0.25, 0.5), (0.7, 1.0)]];
pub const ONWARD: &[&[(f32, f32)]] = &[&[(0.3, 0.0), (0.75, 0.5), (0.3, 1.0)]];

/// Of the lists of devices. ASIO devices have longer details.
const DEVICES_WIDTH: f32 = if cfg!(windows) { 360. } else { 320. };

impl Mixer {
    /// Something to click, also with the keyboard and a screen reader.
    pub fn pressable(
        &self,
        id: String,
        role: Role,
        label: String,
        press: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selector = id.clone();
        div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .role(role)
            .aria_label(label)
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                // a screen reader presses without a mouse
                this.touch_key();
                press(this, window, cx)
            }))
    }

    fn button(
        &self,
        id: String,
        text: &str,
        label: String,
        on: Option<(u32, u32)>,
        press: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (back, front) = on.unwrap_or((BUTTON, SECONDARY));
        self.pressable(id, Role::Switch, label, press, cx)
            .aria_toggled(if on.is_some() { Toggled::True } else { Toggled::False })
            .flex_1()
            .min_w_0()
            .h(px(24.))
            .px(px(4.))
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
            .child(div().min_w_0().truncate().child(text.to_owned()))
    }

    pub fn slider(&self, fader: Fader, name: &str, path: f32, up: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let level = fader.level(self.controls());
        let (db, most) = (level.db(), level.most());
        let id = format!("fader-{}", fader.key());
        let selector = id.clone();
        let (more, less) = (cx.entity().downgrade(), cx.entity().downgrade());
        div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .role(Role::Slider)
            .aria_label(format!("{name} level"))
            .aria_numeric_value(db as f64)
            .aria_min_numeric_value(Level::MIN_DB as f64)
            .aria_max_numeric_value(most as f64)
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = more.update(cx, |this, cx| this.nudge(fader, 1.0, cx));
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = less.update(cx, |this, cx| this.nudge(fader, -1.0, cx));
            })
            .focusable()
            .tab_stop(true)
            .relative()
            .flex_none()
            .rounded(px(4.))
            .cursor_pointer()
            .focus_visible(|s| s.bg(rgb(BUTTON)))
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| match e.keystroke.key.as_str() {
                "up" | "right" => this.nudge(fader, 1.0, cx),
                "down" | "left" => this.nudge(fader, -1.0, cx),
                "enter" => {
                    this.type_value(Value::Fader(fader), window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }))
            .on_mouse_down(MouseButton::Right, Self::typing_click(Value::Fader(fader), cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.take(fader, e.position, e.click_count, path, up);
                    cx.notify();
                }),
            )
    }

    fn fader(&self, fader: Fader, name: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let level = fader.level(self.controls());
        let (db, muted) = (level.db(), level.mute.load(Relaxed));
        let path = TRAVEL - KNOB_HEIGHT;
        let top = (1.0 - fader_position(db, level.most())) * path;
        let zero = (1.0 - fader_position(0.0, level.most())) * path + KNOB_HEIGHT / 2.0;
        self.slider(fader, name, path, true, cx)
            .w(px(32.))
            .h(px(TRAVEL))
            .on_scroll(cx.listener(move |this, e: &ScrollEvent, _, cx| {
                let moved = e.delta.pixel_delta(px(20.));
                // sideways, it's for the strips
                if moved.y.abs() > moved.x.abs() {
                    this.nudge(fader, f32::from(moved.y) / 40.0, cx);
                    cx.stop_propagation();
                }
            }))
            // the path, a mark at 0 dB, and the knob
            .child(div().absolute().left(px(14.)).top_0().w(px(4.)).h_full().rounded(px(2.)).bg(rgb(TRACK)))
            .child(div().absolute().left(px(4.)).top(px(zero - 0.5)).w(px(24.)).h(px(1.)).bg(rgb(0x5b606b)))
            .child(
                div()
                    .absolute()
                    .left(px(2.))
                    .top(px(top))
                    .w(px(28.))
                    .h(px(KNOB_HEIGHT))
                    .rounded(px(5.))
                    .shadow_sm()
                    .bg(rgb(if muted { 0x7a7f89 } else { KNOB }))
                    .flex()
                    .items_center()
                    .child(div().w_full().h(px(2.)).bg(rgb(TRACK))),
            )
    }

    fn meter_of(&self, fader: Fader) -> impl IntoElement {
        let shown = self.meter(fader);
        let highest = fader.strip().map(|s| self.highest[s.place()].lines());
        let channels = fader.strip().map_or(2, |s| self.layout.channels(s));
        // more of them are narrower, and take some of the room beside them
        let (width, gap, left) = match channels {
            1 => (8., 0., 2.),
            2 => (5., 2., 0.),
            4 => (3., 1., -3.),
            6 => (3., 1., -7.),
            _ => (2., 1., -8.),
        };
        let width = px(width);
        // how much the compressor turns down, from the top
        let compressor = fader.strip().filter(|s| s.effects(self.controls()).compressor.on.load(Relaxed));
        let less = compressor.map(|s| self.reduction(s) / MOST);
        let gate = fader.strip().and_then(|s| self.gate(s));
        let draw = move |bounds: Bounds<gpui::Pixels>, (), window: &mut Window, _: &mut gpui::App| {
            // on the usual fader's scale, so that both can be compared, and its colours stay where they are
            let y = |db: f32| bounds.size.height * (1.0 - position(db));
            for (c, db) in shown.into_iter().take(channels).enumerate() {
                let x = bounds.origin.x + px(left) + (width + px(gap)) * c as f32;
                let mut bar = |from: f32, to: f32, colour: u32| {
                    let bar = Bounds::new(point(x, bounds.origin.y + y(to)), size(width, y(from) - y(to)));
                    window.paint_quad(fill(bar, rgb(colour)));
                };
                bar(Level::MIN_DB, Level::MAX_DB, TRACK);
                let steps = [Level::MIN_DB, -18.0, -3.0, Level::MAX_DB];
                for (step, colour) in steps.windows(2).zip(METER) {
                    if db > step[0] {
                        bar(step[0], db.min(step[1]), colour);
                    }
                }
                // the highest of the last moments
                if let Some(db) = highest.map(|h| h[c]).filter(|db| *db > Level::MIN_DB) {
                    let colour = METER[if db <= -18.0 { 0 } else { 1 + (db > -3.0) as usize }];
                    let top = y(db).min(bounds.size.height - px(2.));
                    let line = Bounds::new(point(x, bounds.origin.y + top), size(width, px(2.)));
                    window.paint_quad(fill(line, rgb(colour)));
                }
            }
            let mut bar = |top: gpui::Pixels, height: gpui::Pixels, colour: Rgba| {
                let at = bounds.origin + point(px(17.), top);
                window.paint_quad(fill(Bounds::new(at, size(px(3.), height)), colour));
            };
            // the gate's light is below the compressor's line, which leaves room for it on every strip
            let light = px(14.);
            let line = bounds.size.height - light - px(4.);
            if let Some(less) = less {
                bar(px(0.), line, rgb(TRACK));
                bar(px(0.), line * less, rgb(METER[1]));
            }
            if let Some(open) = gate {
                let top = bounds.size.height - light;
                bar(top, light, rgb(TRACK));
                bar(top, light, Rgba { a: open, ..rgb(METER[0]) });
            }
        };
        // with room for the compressor's and the gate's
        canvas(|_, _, _| (), draw).w(px(16.)).h(px(TRAVEL)).flex_none()
    }

    /// A button that's also a small fader: a click turns the route on or off, and dragging sideways sets its level.
    #[allow(clippy::too_many_arguments)]
    fn route(
        &self,
        from: Fader,
        to: usize,
        id: String,
        text: &str,
        label: String,
        (colour, front): (u32, u32),
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let controls = self.controls();
        let on = from.routed(controls, to);
        let db = from.routes(controls).map_or(0.0, |r| r.db(to));
        let held = self.dragged
            && matches!(self.drag.as_ref().map(|d| d.held()), Some(Held::Route(f, t, _)) if (f, t) == (from, to));
        let quieter = on && db < -0.05;
        let label = if quieter { format!("{label}, {db:.1} dB") } else { label };
        let back: Background = if quieter {
            // two colours with a sharp edge between them
            let edge = route_position(db);
            let (full, rest) = (rgb(colour), rgb(dimmed(colour)));
            linear_gradient(90., linear_color_stop(full, edge), linear_color_stop(rest, edge + 0.001))
        } else {
            rgb(if on { colour } else { BUTTON }).into()
        };
        let name = div().min_w_0().truncate();
        let texts = match () {
            _ if held && !on => vec![name.child("Off")],
            _ if held => vec![name.child(if quieter { format!("{db:.1} dB") } else { "0 dB".into() })],
            _ if quieter => {
                let short = if db > -0.95 { format!("{db:.1}") } else { format!("{db:.0}") };
                vec![name.flex_1().child(text.to_owned()), div().flex_none().child(short)]
            }
            _ => vec![name.child(text.to_owned())],
        };
        let selector = id.clone();
        let (more, less) = (cx.entity().downgrade(), cx.entity().downgrade());
        div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .role(Role::Switch)
            .aria_label(label)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = more.update(cx, |this, cx| this.nudge_route(from, to, 1.0, cx));
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = less.update(cx, |this, cx| this.nudge_route(from, to, -1.0, cx));
            })
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| match e.keystroke.key.as_str() {
                "right" => this.nudge_route(from, to, 1.0, cx),
                "left" => this.nudge_route(from, to, -1.0, cx),
                _ => {}
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.take_route(from, to, e.position);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| this.open_matrix(from, to, window, cx)),
            )
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                if !(this.dragged && matches!(e, ClickEvent::Mouse(_))) {
                    this.switch_route(from, to, cx);
                }
            }))
            .flex_none()
            .h(px(24.))
            .px(px(4.))
            .gap(px(2.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .when(!held, |d| d.hover(|s| s.opacity(0.85)))
            .bg(back)
            .text_color(rgb(if on { front } else { SECONDARY }))
            .text_size(px(11.))
            .children(texts)
    }

    /// A button for each bus, in the same order on every strip.
    fn routes(&self, fader: Fader, name: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let controls = self.controls().clone();
        let mut all = div().id(SharedString::from(format!("routes-{}", fader.key())));
        let kinds = [true, false].map(|physical| {
            let is = move |g: &Goes| matches!(g, Goes::Device(_)) == physical;
            (self.layout.buses.iter().filter(move |b| is(&b.goes)), if physical { PHYSICAL } else { VIRTUAL })
        });
        for (buses, colour) in kinds {
            for bus in buses {
                let to = bus.index;
                if fader == Fader::Bus(to) {
                    all = all.child(div().h(px(24.)).flex_none());
                    continue;
                }
                let id = format!("route-{}-{to}", fader.key());
                let label = format!("{name} to {}", bus.name);
                if let Fader::Bus(b) = fader
                    && !fader.routed(&controls, to)
                    && controls.would_loop(b, to)
                {
                    let label = format!("{label}: not possible, it comes back here");
                    let button = self.button(id, &bus.name, label, None, |_, _, _| (), cx);
                    all = all.child(button.flex_none().line_through().opacity(0.4).cursor_default());
                    continue;
                }
                all = all.child(self.route(fader, to, id, &bus.name, label, colour, cx));
            }
        }
        all.flex_1().min_w_0().h(px(TRAVEL)).overflow_y_scroll().flex().flex_col().gap(px(4.))
    }

    fn source(&self, source: &SourcePlace, alone: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let (slot, name) = (&self.status.sources[source.index], self.label(source));
        let (index, network) = (source.index, matches!(source.from, From::Vban(_)));
        let problem = slot.problem.clone().filter(|_| !is_waiting(slot));
        let fader = Fader::Source(source.index);
        let db = fader.level(self.controls()).db();
        // a single source needs no volume of its own, but one that was changed has to show
        let volume = (!alone || db.abs() > 0.05).then(|| {
            self.slider(fader, &name, VOLUME, false, cx)
                .w(px(VOLUME))
                .h(px(16.))
                .child(div().absolute().left_0().top(px(6.)).w_full().h(px(4.)).rounded(px(2.)).bg(rgb(TRACK)))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6.))
                        .w(px(VOLUME * position(db)))
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(rgb(SECONDARY)),
                )
                .children(self.typed_field(Value::Fader(fader)).map(|field| over(field, -3.).right_0()))
        });
        let colour = match &problem {
            Some(_) => PROBLEM,
            None if is_waiting(slot) => SECONDARY,
            None => TEXT,
        };
        div()
            .flex_none()
            .child(
                div()
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .id(SharedString::from(format!("source-name-{index}")))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(colour))
                            // the row below does that for the keyboard
                            .when(network, |s| {
                                s.cursor_pointer().on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_menu(List::Stream(index), window, cx);
                                }))
                            })
                            .child(name),
                    )
                    .children(self.channel_chip(fader, cx))
                    .children(volume),
            )
            // a stream has a row for that
            .children(
                problem
                    .filter(|_| !network)
                    .map(|p| div().pb(px(4.)).text_size(px(10.)).text_color(rgb(SECONDARY)).child(p)),
            )
    }

    /// Whether something is in a strip: itself, or one of its sources.
    fn has(&self, strip: Fader, what: Fader) -> bool {
        let source =
            |i: usize| self.layout.input(i).is_some_and(|i| i.sources.iter().any(|s| what == Fader::Source(s.index)));
        strip == what || matches!(strip, Fader::Input(i) if source(i))
    }

    /// A strip's name: a click opens its menu, and dragging it moves the strip.
    fn strip_name(&self, fader: Fader, label: String, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = format!("menu-{}", fader.key());
        let selector = id.clone();
        div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .role(Role::Button)
            .aria_label(label)
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.dragged = false;
                    this.hold(Held::Strip(fader), e.position, [0.0; 2], [f32::INFINITY; 2]);
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                if !(this.dragged && matches!(e, ClickEvent::Mouse(_))) {
                    this.touch_key();
                    this.open_menu(List::Strip(fader), window, cx);
                }
            }))
    }

    pub fn strip(&self, fader: Fader, name: &str, cx: &mut Context<Self>) -> AnyElement {
        let level = fader.level(self.controls());
        let (db, muted) = (level.db(), level.mute.load(Relaxed));
        let key = fader.key();
        let link = |id: String, text: &'static str, list: List, cx: &mut Context<Self>| {
            self.pressable(
                id,
                Role::Button,
                format!("{name}: {text}"),
                move |this, window, cx| this.open_menu(list, window, cx),
                cx,
            )
            .flex_none()
            .h(px(18.))
            .rounded(px(3.))
            .text_color(rgb(SECONDARY))
            .hover(|s| s.text_color(rgb(TEXT)))
            .focus_visible(|s| s.text_color(rgb(TEXT)).bg(rgb(BUTTON)))
            .child(text)
        };
        let mut below = div()
            .id(SharedString::from(format!("below-{key}")))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .text_size(px(11.));
        let (mut kind, mut wrong) = ("Virtual bus", false);
        let (mut solo, mut under) = (None, None);
        let options = fader.strip().map(|s| self.options(s, name, cx));
        match fader {
            Fader::Input(i) => {
                let sources = self.layout.input(i).map(|i| i.sources.as_slice()).unwrap_or_default();
                let problem = |s: &SourcePlace| {
                    let slot = &self.status.sources[s.index];
                    slot.problem.is_some() && !is_waiting(slot)
                };
                wrong = sources.iter().any(problem);
                kind = match sources {
                    _ if wrong => "Not open",
                    [] => "No sources",
                    _ if sources.iter().all(|s| matches!(s.from, From::Device(_))) => "Device",
                    _ if sources.iter().all(|s| s.from == From::Sendspin) => "Sendspin speaker",
                    _ if sources.iter().all(|s| matches!(s.from, From::Vban(_))) => "VBAN stream",
                    _ => "Virtual input",
                };
                for source in sources {
                    let sendspin = source.from == From::Sendspin;
                    below = below.child(self.source(source, sources.len() == 1 && !sendspin, cx));
                    below = below.children(self.sendspin_state(Strip::Input(i), name, cx).filter(|_| sendspin));
                    below = below.children(self.stream_state(source, cx));
                }
                below = below.child(link(format!("add-source-{i}"), "+ Add source", List::Sources(i), cx));
                under = Some(List::Sources(i));
                let on = self.controls().inputs[i].solo.load(Relaxed).then_some(SOLOED);
                let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    this.controls().inputs[i].solo.fetch_xor(true, Relaxed);
                    cx.notify();
                };
                solo = Some(self.button(format!("solo-{key}"), "Solo", format!("Solo {name}"), on, press, cx));
            }
            Fader::Bus(b) => {
                let slot = &self.status.buses[b];
                let physical = matches!(self.layout.bus(b).map(|b| &b.goes), Some(Goes::Device(_)));
                let (microphone, daw) = match self.layout.bus(b).map(|b| &b.goes) {
                    Some(Goes::Virtual { microphone, daw }) => (*microphone, *daw),
                    _ => (false, false),
                };
                wrong = slot.problem.is_some();
                kind = match (wrong, physical) {
                    (true, _) => "Not open",
                    (_, true) => "Physical bus",
                    (_, false) => "Virtual bus",
                };
                let (what, more) = match (physical, microphone, daw) {
                    (true, ..) => (slot.name.clone(), None),
                    (_, true, _) => ("Microphone in apps".into(), daw.then_some("Microphone in DAWs")),
                    (_, _, true) => ("Microphone in DAWs".into(), None),
                    _ => ("Only to other buses".into(), None),
                };
                let what = div()
                    .h(px(20.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().truncate().child(what))
                    .children(self.channel_chip(fader, cx));
                let more = more.map(|text| div().h(px(20.)).flex_none().truncate().child(text));
                let recorder = self.recorder_rows(b, name, cx);
                if let Some(now) = self.recorder_kind(b) {
                    (kind, wrong) = now;
                }
                let goes = recorder.is_none().then_some(what);
                below = below.children(recorder).children(goes).children(more).children(
                    slot.problem
                        .clone()
                        .map(|p| div().pb(px(4.)).text_size(px(10.)).text_color(rgb(SECONDARY)).child(p)),
                );
                if physical {
                    let list = List::Outputs(Some(b));
                    let volume = self.device_volume(b).map(|v| div().text_color(rgb(SECONDARY)).child(format!("{v}%")));
                    let change = link(format!("device-{key}"), "Change device", list, cx);
                    below = below.child(div().flex_none().flex().justify_between().child(change).children(volume));
                    under = Some(list);
                }
                let apart = physical || self.layout.bus(b).is_none_or(|b| b.recorder.is_some());
                if HEARS && !apart {
                    let list = List::Listeners(b);
                    below = below.children(self.hearing(b, cx));
                    below = below.child(link(format!("add-listener-{b}"), "+ Add application", list, cx));
                    under = Some(list);
                }
                below = below.children(self.sendspin_state(Strip::Bus(b), name, cx));
                below = below.children(self.sent_state(b, cx));
            }
            _ => {}
        }

        let channels = fader.strip().map_or(2, |s| self.layout.channels(s));
        let kind = match channels {
            1 => format!("{kind}, mono"),
            2 => kind.to_owned(),
            _ => format!("{kind}, {channels} channels"),
        };
        let title = match &self.renaming {
            Some((now, field)) if *now == fader => {
                div().w_full().h(px(18.)).child(div().mx(px(-6.)).mt(px(-5.)).child(field.clone())).into_any_element()
            }
            _ => self
                .strip_name(fader, format!("{name}, {kind}: rename and more"), cx)
                .w_full()
                .h(px(18.))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(px(3.))
                .hover(|s| s.bg(rgb(BUTTON)))
                .focus_visible(|s| s.bg(rgb(BUTTON)))
                .text_size(px(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
                .child(icon(10., SECONDARY, DOWN))
                .into_any_element(),
        };
        let mute = self.button(
            format!("mute-{key}"),
            "Mute",
            format!("Mute {name}"),
            muted.then_some(MUTED),
            move |this, _, cx| this.toggle(fader, cx),
            cx,
        );
        let shown = self.typed_number(Value::Fader(fader), level_text(db), false, cx);
        let peak = fader.strip().and_then(|s| self.peak(s, name, cx));
        let shown = div().flex().justify_between().child(shown).children(peak);
        let wave = fader.strip().map(|s| self.wave(s, name, cx));
        // where lists open: under the name, or over the sources, as there's little room below them
        let menu = match &self.menu {
            Some(menu) if menu.list == List::Strip(fader) => Some((6., 48., self.list(menu, cx))),
            Some(menu) if Some(menu.list) == under => Some((6., 132., self.list(menu, cx))),
            // beside it, so that its fader and buttons stay visible
            Some(Menu { list: List::Sendspin(s), focus, .. }) if Some(*s) == fader.strip() => {
                Some((STRIP_WIDTH + 4., 180., self.sendspin_panel(*s, name, focus, cx)))
            }
            Some(Menu { list: List::Streams(i), focus, .. }) if fader == Fader::Input(*i) => {
                Some((STRIP_WIDTH + 4., 180., self.streams_panel(*i, name, focus, cx)))
            }
            Some(Menu { list: List::Stream(s), focus, .. }) if self.has(fader, Fader::Source(*s)) => {
                self.stream_panel(*s, focus, cx).map(|panel| (STRIP_WIDTH + 4., 180., panel))
            }
            Some(Menu { list: List::Sent(b), focus, .. }) if fader == Fader::Bus(*b) => {
                self.sent_panel(*b, name, focus, cx).map(|panel| (STRIP_WIDTH + 4., 180., panel))
            }
            Some(Menu { list: List::Recorder(b), focus, .. }) if fader == Fader::Bus(*b) => {
                self.recorder_panel(*b, name, focus, cx).map(|panel| (STRIP_WIDTH + 4., 180., panel))
            }
            Some(Menu { list: List::Channels(f), focus, .. }) if self.has(fader, *f) => {
                Some((6., 180., self.channel_panel(*f, focus, cx)))
            }
            _ => None,
        };
        div()
            .relative()
            .flex_none()
            .w(px(STRIP_WIDTH))
            .min_h(px(STRIP_HEIGHT))
            .h_full()
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(rgb(STRIP))
                    .child(
                        div().flex_none().h(px(34.)).child(title).child(
                            div()
                                .h(px(16.))
                                .text_size(px(11.))
                                .text_color(rgb(if wrong { PROBLEM } else { SECONDARY }))
                                .child(kind),
                        ),
                    )
                    .children(wave)
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(8.))
                            .child(self.fader(fader, name, cx))
                            .child(self.meter_of(fader))
                            .child(self.routes(fader, name, cx)),
                    )
                    .child(div().flex_none().h(px(14.)).line_height(px(14.)).text_size(px(11.)).child(shown))
                    .child(div().flex().flex_none().gap(px(6.)).child(mute).children(solo))
                    .children(options)
                    .child(div().flex_none().h(px(1.)).bg(rgb(LINE)))
                    .child(below),
            )
            .children(menu.map(|(left, top, list)| div().absolute().top(px(top)).left(px(left)).child(list)))
            .into_any_element()
    }

    fn add(
        &self,
        id: &'static str,
        text: &'static str,
        label: &'static str,
        list: Option<List>,
        press: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let menu = match &self.menu {
            Some(menu) if Some(menu.list) == list => Some(self.list(menu, cx)),
            _ => None,
        };
        let tile = self
            .pressable(id.into(), Role::Button, label.into(), press, cx)
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_dashed()
            .border_color(rgb(LINE))
            .hover(|s| s.bg(rgb(STRIP)))
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .text_size(px(11.))
            .text_color(rgb(SECONDARY))
            .child(icon(14., SECONDARY, PLUS))
            .child(div().flex().flex_col().items_center().child("Add").child(text));
        div()
            .relative()
            .flex_none()
            .w(px(64.))
            .min_h(px(STRIP_HEIGHT))
            .h_full()
            .child(tile)
            .children(menu.map(|m| div().absolute().top(px(132.)).left(px(6.)).child(m)))
            .into_any_element()
    }

    pub fn list(&self, menu: &Menu, cx: &mut Context<Self>) -> AnyElement {
        let label = |s: &SourcePlace| self.label(s);
        let found = menu.found.as_ref();
        let (title, rows, width) = match menu.list {
            List::Strip(fader) => {
                ("What to do", Some(choices::strip(&self.layout, fader, menu.volume.as_deref(), label)), 320.)
            }
            List::Sound => {
                let main = self.status.master.and_then(|b| self.layout.bus(b));
                let main = main.map_or("the main output", |b| &b.name);
                let device = menu.device.as_ref();
                let rows = device.and_then(|d| choices::buffers(&self.layout, &self.status, d));
                let rows = rows.unwrap_or_else(|| choices::sound(&self.layout, &self.status, main));
                ("Buffer and sample rate", Some(rows), 300.)
            }
            List::Virtual => ("Add a bus", Some(choices::virtual_kinds()), 218.),
            List::Main => ("Main output", Some(choices::main_output(&self.layout, &self.status)), 300.),
            List::OtherMicrophone => {
                let chosen = self.layout.microphone.as_deref();
                let usual = busmix_io::platform::usual_microphone;
                let rows = found.map(|(devices, _)| hearing::microphones(chosen, devices, usual));
                ("Microphone for all other applications", rows, 340.)
            }
            List::SystemOutput => ("Sound goes to", Some(output::inputs(&self.layout)), 340.),
            List::VolumeButtons => {
                ("Volume buttons control", Some(output::volumes(&self.layout, self.status.master)), 340.)
            }
            List::Sources(input) => {
                let rows = found.map(|(devices, apps)| choices::sources(&self.layout, input, devices, apps, label));
                ("Sources", rows, DEVICES_WIDTH)
            }
            List::Listeners(bus) => {
                let name = |app: &str| self.app_name(app);
                let rows = found.map(|(_, apps)| hearing::rows(&self.layout, bus, apps, &self.listeners, name));
                ("Applications", rows, 320.)
            }
            // drawn by their own panels
            List::Remote
            | List::Settings
            | List::Scenes
            | List::Presets(_)
            | List::Effects(_)
            | List::Plugins(_)
            | List::Picker(_)
            | List::Matrix(_)
            | List::Analyzer(_)
            | List::Delay(_)
            | List::Loudness(_)
            | List::Insert(_)
            | List::Sendspin(_)
            | List::Streams(_)
            | List::Stream(_)
            | List::Sent(_)
            | List::Recorder(_)
            | List::Channels(_) => ("", Some(vec![]), 0.),
            List::End(end) => {
                let rows = found.map(|(devices, _)| {
                    let name = || self.end_status(end).map(|s| s.name.clone()).unwrap_or_default();
                    choices::end(&self.layout, end, devices, name)
                });
                ("Devices", rows, DEVICES_WIDTH)
            }
            List::Outputs(bus) => {
                let rows = found.map(|(devices, _)| {
                    let name = || bus.map(|b| self.status.buses[b].name.clone()).unwrap_or_default();
                    choices::outputs(&self.layout, bus.and_then(|b| self.layout.bus(b)), devices, name)
                });
                ("Devices", rows, DEVICES_WIDTH)
            }
        };
        let mut below = 0;
        let mut items: Vec<AnyElement> = match rows {
            None => vec![
                div()
                    .p(px(8.))
                    .text_color(rgb(SECONDARY))
                    .child(if matches!(menu.list, List::Listeners(_)) {
                        "Looking for applications"
                    } else {
                        "Looking for devices"
                    })
                    .into_any_element(),
            ],
            Some(rows) => {
                // what's under the line is always visible
                below = rows.iter().rposition(|r| *r == Row::Line).map_or(0, |line| rows.len() - line);
                rows.into_iter().map(|row| self.row(row, cx)).collect()
            }
        };
        let below = items.split_off(items.len() - below);
        // the window with an insert can be low
        let low = menu.list.tab().is_some();
        let most = if low { (f32::from(self.options_size.height) - 80.0).min(400.0) } else { 400.0 };
        let list = div()
            .id("list")
            .role(Role::Menu)
            .aria_label(title)
            .track_focus(&menu.focus)
            .tab_stop(true)
            .occlude()
            .w(px(width))
            .flex()
            .flex_col()
            .p(px(5.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .shadow_lg()
            .bg(rgb(POPUP))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .child(div().id("rows").max_h(px(most)).min_h_0().overflow_y_scroll().flex().flex_col().children(items))
            .children(below);
        // at the bottom of the window it opens upwards
        let corner = if matches!(menu.list, List::Sound | List::Main) { Anchor::BottomLeft } else { Anchor::TopLeft };
        let list = anchored().anchor(corner).snap_to_window_with_margin(px(8.)).child(list);
        deferred(list).with_priority(2).into_any_element()
    }

    fn row(&self, row: Row, cx: &mut Context<Self>) -> AnyElement {
        match row {
            Row::Title(text) => div()
                .flex_none()
                .h(px(26.))
                .pt(px(8.))
                .pl(px(28.))
                .text_size(px(11.))
                .text_color(rgb(SECONDARY))
                .child(text)
                .into_any_element(),
            Row::Note(text) => note(text, SECONDARY).into_any_element(),
            Row::Problem(text) => note(text, PROBLEM).into_any_element(),
            Row::Off { text, detail } => div()
                .flex_none()
                .h(px(28.))
                .pl(px(28.))
                .pr(px(8.))
                .flex()
                .items_center()
                .justify_between()
                .text_color(rgb(OFF))
                .child(text)
                .child(div().text_size(px(11.)).max_w(px(140.)).truncate().child(detail))
                .into_any_element(),
            Row::Channels(fader, now) => self.channel_row(fader, now, cx),
            Row::Button { text, act } => {
                let label = text.clone();
                let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.act(act.clone(), "", window, cx);
                };
                let button = self
                    .pressable(format!("button-{text}"), Role::Button, label, press, cx)
                    .h(px(24.))
                    .px(px(10.))
                    .max_w_full()
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .bg(rgb(HIGHLIGHT))
                    .hover(|s| s.bg(rgb(POPUP_BORDER)))
                    .focus_visible(|s| s.bg(rgb(POPUP_BORDER)))
                    .text_size(px(11.))
                    .child(div().truncate().child(text));
                div().flex_none().flex().pl(px(28.)).pr(px(8.)).py(px(4.)).child(button).into_any_element()
            }
            Row::Line | Row::Break => div().flex_none().h(px(1.)).my(px(1.)).bg(rgb(POPUP_BORDER)).into_any_element(),
            Row::Back(text, act) => {
                let label = format!("{text}. Back to all devices");
                let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.act(act.clone(), "", window, cx);
                };
                self.pressable("back".into(), Role::MenuItem, label, press, cx)
                    .flex_none()
                    .h(px(28.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(5.))
                    .hover(|s| s.bg(rgb(HIGHLIGHT)))
                    .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                    .child(div().size(px(10.)).flex_none().pl(px(2.)).child(icon(8., SECONDARY, BACK)))
                    .child(div().flex_1().min_w_0().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(text))
                    .into_any_element()
            }
            Row::Open { text, detail, own, act } => {
                let label = format!("{text}. {detail}. Opens its sizes");
                let id = format!("{act:?}");
                let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.act(act.clone(), "", window, cx);
                };
                let selector = format!("open-{text}");
                self.pressable(id, Role::MenuItem, label, press, cx)
                    .debug_selector(move || selector)
                    .flex_none()
                    .h(px(28.))
                    .pl(px(28.))
                    .pr(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(5.))
                    .hover(|s| s.bg(rgb(HIGHLIGHT)))
                    .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                    .child(div().flex_1().min_w_0().truncate().child(text))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.))
                            .text_color(rgb(if own { TEXT } else { SECONDARY }))
                            .child(detail),
                    )
                    .child(icon(7., if own { TEXT } else { SECONDARY }, ONWARD))
                    .into_any_element()
            }
            Row::Kind { text, detail, act } => {
                let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.act(act.clone(), text, window, cx);
                };
                let label = format!("{text}. {detail}");
                self.pressable(format!("choice-{text}"), Role::MenuItem, label, press, cx)
                    .flex_none()
                    .h(px(42.))
                    .px(px(10.))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .rounded(px(5.))
                    .hover(|s| s.bg(rgb(HIGHLIGHT)))
                    .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                    .child(div().text_size(px(12.)).child(text))
                    .child(div().text_size(px(11.)).text_color(rgb(SECONDARY)).child(detail))
                    .into_any_element()
            }
            Row::Item { text, detail, chosen, act } => {
                let label = if detail.is_empty() { text.clone() } else { format!("{text}. {detail}") };
                let colour = if act == Act::Remove { PROBLEM } else { TEXT };
                let name = text.clone();
                // the same in a changed list, so that it keeps the keyboard
                let id = format!("{act:?}");
                let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.act(act.clone(), &name, window, cx);
                };
                let selector = format!("choice-{text}");
                self.pressable(id, Role::MenuItemCheckBox, label, press, cx)
                    .debug_selector(move || selector)
                    .aria_toggled(if chosen { Toggled::True } else { Toggled::False })
                    .flex_none()
                    .h(px(28.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(5.))
                    .hover(|s| s.bg(rgb(HIGHLIGHT)))
                    .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                    .child(div().size(px(10.)).flex_none().children(chosen.then(|| icon(10., TEXT, TICK))))
                    .child(div().flex_1().min_w_0().truncate().text_color(rgb(colour)).child(text))
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(140.))
                            .truncate()
                            .text_size(px(11.))
                            .text_color(rgb(if detail == choices::GONE { PROBLEM } else { SECONDARY }))
                            .child(detail),
                    )
                    .into_any_element()
            }
        }
    }

    /// A line under the strips: what needs attention, or that all is well.
    /// Shows something, and opens its list over it.
    fn foot_button(
        &self,
        id: &str,
        text: String,
        label: String,
        colour: u32,
        list: List,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let open = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(list, window, cx);
        };
        // the settings lead to another list in their place
        let under = |l: List| matches!(l, List::OtherMicrophone | List::SystemOutput | List::VolumeButtons);
        let here = |m: &&Menu| m.list == list || list == List::Settings && under(m.list);
        let shown = self.menu.as_ref().filter(here).map(|menu| match menu.list {
            List::Remote => self.remote_panel(&menu.focus, cx),
            List::Settings => self.settings_panel(&menu.focus, cx),
            List::Scenes => self.scenes_panel(&menu.focus, cx),
            _ => self.list(menu, cx),
        });
        let button = self
            .pressable(id.into(), Role::Button, label, open, cx)
            .max_w(px(220.))
            .h(px(21.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .bg(rgb(BUTTON))
            .hover(|s| s.bg(rgb(HIGHLIGHT)))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .text_color(rgb(colour))
            .child(div().min_w_0().truncate().child(text));
        let shown = shown.map(|list| div().absolute().top(px(-6.)).left_0().child(list));
        div().relative().flex_none().child(button).children(shown)
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let main = self.status.master.and_then(|b| self.layout.bus(b));
        let main = main.map_or("No output connected".to_owned(), |b| b.name.clone());
        let label = format!("Main output: {main}. Opens the outputs to choose from");
        let main = self.foot_button("main", main, label, TEXT, List::Main, cx);
        let in_use = choices::sound_in_use(self.layout.sound, &self.status);
        let label = format!("{in_use}: buffer and sample rate");
        let sound = self.foot_button("sound", in_use, label, TEXT, List::Sound, cx);
        let (remote, wrong) = self.remote.summary();
        let label = format!("{remote}. Opens the settings of remote control");
        let remote = self.foot_button("remote", remote, label, if wrong { PROBLEM } else { TEXT }, List::Remote, cx);
        let settings = self.foot_button("settings", "Settings".into(), "Settings".into(), TEXT, List::Settings, cx);
        let scene = self.scene_summary();
        let label = format!("{scene}. Opens the scenes to choose from");
        let scene = self.foot_button("scenes", scene, label, TEXT, List::Scenes, cx);
        let keys = self.keys_summary();
        let keys = self
            .pressable("keys".into(), Role::Button, format!("{keys}. Opens their window"), Self::open_keys, cx)
            .flex_none()
            .h(px(21.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .bg(rgb(BUTTON))
            .hover(|s| s.bg(rgb(HIGHLIGHT)))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .text_color(rgb(TEXT))
            .child(keys);
        let update = self.update_button(cx);
        let (saving, wrong) = match (&self.problem, &self.save_problem, &self.file) {
            (Some(problem), _, _) => (problem.clone(), true),
            (_, Some(problem), _) => (format!("Changes aren't saved: {problem}"), true),
            (_, _, Some(_)) => (String::new(), false),
            _ => ("Changes to this setup aren't saved".into(), false),
        };
        div()
            .flex_none()
            .h(px(42.))
            .px(px(16.))
            .flex()
            .items_center()
            .gap(px(12.))
            .text_size(px(11.))
            .text_color(rgb(SECONDARY))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(main)
                    .child(sound)
                    .child(scene)
                    .child(keys)
                    .child(remote)
                    .child(settings)
                    .children(update),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .when(wrong, |d| d.text_color(rgb(PROBLEM)))
                    .child(saving),
            )
            .child(self.step_buttons(cx))
    }

    /// While a fader or a route is held, the mouse may be anywhere, even outside the window.
    pub fn follow(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mixer = cx.entity().downgrade();
        let listen = move |_: Bounds<gpui::Pixels>, (), window: &mut Window, _: &mut gpui::App| {
            let moved = mixer.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = moved.update(cx, |this, cx| {
                        let before = this.moving.is_some();
                        this.drag_to(e, cx);
                        if !before && this.moving.is_some() {
                            // what had the keyboard moves too, and Escape has to work
                            window.focus(&this.focus, cx);
                        }
                    });
                }
            });
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = mixer.update(cx, |this, cx| {
                        this.let_go();
                        cx.notify();
                    });
                }
            });
        };
        canvas(|_, _, _| (), listen).absolute().size_0()
    }
}

fn note(text: String, colour: u32) -> Div {
    let note = div().flex_none().w_full().pl(px(28.)).pr(px(12.)).pt(px(3.)).pb(px(8.));
    note.text_size(px(11.)).line_height(px(14.)).text_color(rgb(colour)).child(text)
}

/// Drawn by us, so that it's dark whatever the system's colours are. The buttons in it are the Mac's.
fn title_bar() -> impl IntoElement {
    div()
        .id("title-bar")
        .flex_none()
        .h(px(40.))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(TITLE_BAR))
        .text_size(px(13.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .on_mouse_down(MouseButton::Left, |e, window, _| {
            if e.click_count == 2 { window.titlebar_double_click() } else { window.start_window_move() }
        })
        .child("Busmix")
}

fn heading(title: &'static str, colour: u32) -> Div {
    let heading = div().flex_none().h(px(20.)).text_size(px(13.)).font_weight(gpui::FontWeight::SEMIBOLD);
    heading.whitespace_nowrap().text_color(rgb(colour)).child(title)
}
/// What scrolls by itself
fn side(id: &'static str, scroll: &gpui::ScrollHandle) -> Stateful<Div> {
    div().id(id).flex_1().min_w_0().min_h_0().overflow_x_scroll().track_scroll(scroll).flex().gap(px(8.))
}
/// Strips with a title over the first
fn under(title: &'static str, colour: u32, strips: Vec<AnyElement>, apart: bool) -> impl Iterator<Item = Div> {
    strips.into_iter().enumerate().map(move |(at, strip)| {
        let first = at == 0;
        div()
            .flex_none()
            .h_full()
            .when(first && apart, |d| d.ml(px(16.)))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(heading(if first { title } else { "" }, colour))
            .child(div().flex_1().min_h_0().flex().child(strip))
    })
}

impl Render for Mixer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update();
        window.request_animation_frame();
        self.scroll_moving();
        let strips = |kind: Kind, cx: &mut Context<Self>| -> Vec<_> {
            self.in_order(kind).iter().map(|(fader, name)| self.strip_or_place(*fader, name, cx)).collect()
        };
        let mut inputs = strips(Kind::Inputs, cx);
        let mut kinds = [strips(Kind::Physical, cx), strips(Kind::Virtual, cx)];
        // its list belongs to the new strip, which is there by the next frame
        inputs.push(self.add("add-input", "input", "Add input", None, Self::add_input, cx));
        let new = List::Outputs(None);
        let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| this.open_menu(new, window, cx);
        kinds[0].push(self.add("add-physical", "bus", "Add physical bus", Some(new), press, cx));
        let new = List::Virtual;
        let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| this.open_menu(new, window, cx);
        kinds[1].push(self.add("add-virtual", "bus", "Add virtual bus or recorder", Some(new), press, cx));
        let [physical, virtual_] = kinds;
        let size = window.viewport_size();
        (self.width, self.height) = (size.width.into(), size.height.into());
        let left = self.split_at();
        self.actions(div().id("mixer"), cx)
            .role(Role::Application)
            .aria_label("Busmix")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(WINDOW))
            .text_color(rgb(TEXT))
            .line_height(px(16.))
            .child(self.watch(cx))
            .children(self.drag.is_some().then(|| self.follow(cx)))
            .children(cfg!(target_os = "macos").then(title_bar))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .pt(px(12.))
                    .flex()
                    .child(
                        div()
                            .flex_none()
                            .w(px(left))
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(heading("Inputs", TEXT).pl(px(16.)))
                            .child(side("inputs", &self.sides[0]).pl(px(16.)).pr(px(6.)).children(inputs)),
                    )
                    .child(self.split_line(cx))
                    .child(
                        side("buses", &self.sides[1])
                            .pl(px(6.))
                            .pr(px(16.))
                            .children(under("Physical buses", PHYSICAL.0, physical, false))
                            .children(under("Virtual buses", VIRTUAL.0, virtual_, true)),
                    ),
            )
            .child(self.footer(cx))
            .children(self.lifted(cx))
            // under an open list: a click anywhere else only closes it
            .children(self.menu.is_some().then(|| {
                let close = cx.listener(|this, _: &MouseDownEvent, window, cx| this.close_menu(window, cx));
                let cover = div().id("cover").absolute().top_0().left_0().size_full().occlude();
                deferred(cover.on_mouse_down(MouseButton::Left, close)).with_priority(1)
            }))
    }
}

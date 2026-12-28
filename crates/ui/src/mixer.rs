use crate::timing::Timing;
use busmix_io::engine::{BUSES, Controls, INPUTS, Level};
use busmix_io::{Session, SlotStatus, Status, bus_name};
use gpui::{
    AccessibleAction, AnyElement, Context, DispatchPhase, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Render, Role, ScrollEvent, SharedString, Toggled, Window, canvas, div, fill,
    point, prelude::*, px, rgb, size,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const BACKGROUND: u32 = 0x15171c;
const PANEL: u32 = 0x1e2128;
const LINE: u32 = 0x2d323c;
const TEXT: u32 = 0xe4e7ec;
const FAINT: u32 = 0x949cab;
const ROUTED: u32 = 0x2f9e6e;
const MUTED: u32 = 0xd9483b;
const SOLOED: u32 = 0xd9a13b;

/// Height of a fader's path
const TRAVEL: f32 = 300.0;
const KNOB: f32 = 22.0;
/// How fast meters fall, in dB per second
const FALL: f32 = 26.0;

/// A fader: an input's or a bus's.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fader {
    Input(usize),
    Bus(usize),
}

impl Fader {
    fn index(self) -> usize {
        match self {
            Fader::Input(i) => i,
            Fader::Bus(b) => INPUTS + b,
        }
    }
    fn level(self, controls: &Controls) -> &Level {
        match self {
            Fader::Input(i) => &controls.inputs[i].level,
            Fader::Bus(b) => &controls.buses[b].level,
        }
    }
    fn label(self) -> String {
        match self {
            Fader::Input(i) => format!("Input {}", i + 1),
            Fader::Bus(b) => format!("Bus {}", bus_name(b)),
        }
    }
}

struct Drag {
    fader: Fader,
    from: Pixels,
    /// The fader's position when it was taken, 0 to 1
    position: f32,
}

pub struct Mixer {
    session: Session,
    status: Status,
    /// Shown on each meter, in dB
    meters: [[f32; 2]; INPUTS + BUSES],
    drag: Option<Drag>,
    timing: Timing,
}

/// Where a level is on the fader, 0 to 1. Most of the path is for the levels used most.
fn position(db: f32) -> f32 {
    let x = ((db - Level::MIN_DB) / (Level::MAX_DB - Level::MIN_DB)).clamp(0.0, 1.0);
    x.powf(1.6)
}
fn decibels(position: f32) -> f32 {
    Level::MIN_DB + position.clamp(0.0, 1.0).powf(1.0 / 1.6) * (Level::MAX_DB - Level::MIN_DB)
}

fn toggle(button: &AtomicBool) {
    button.fetch_xor(true, Relaxed);
}

fn describe(slot: &SlotStatus) -> (String, String, bool) {
    if slot.unused {
        return ("Not used".into(), String::new(), false);
    }
    match &slot.problem {
        Some(problem) => (slot.name.clone(), problem.clone(), true),
        None if slot.silent => (slot.name.clone(), "Only silence so far".into(), false),
        None if slot.rate == 0 => (slot.name.clone(), "Starting".into(), false),
        None => (slot.name.clone(), format!("{} kHz", slot.rate as f32 / 1000.0), false),
    }
}

impl Mixer {
    pub fn new(session: Session) -> Self {
        let status = session.status();
        let meters = [[Level::MIN_DB; 2]; INPUTS + BUSES];
        Self { session, status, meters, drag: None, timing: Timing::new() }
    }

    pub fn controls(&self) -> &Arc<Controls> {
        self.session.controls()
    }

    /// Reads the audio side.
    fn update(&mut self) {
        let fall = self.timing.frame().as_secs_f32() * FALL;
        self.status = self.session.status();
        let controls = self.session.controls();
        let levels = controls.inputs.iter().map(|s| &s.level).chain(controls.buses.iter().map(|b| &b.level));
        for (shown, level) in self.meters.iter_mut().zip(levels) {
            for (shown, peak) in shown.iter_mut().zip(level.take_peaks()) {
                *shown = (20.0 * peak.log10()).max(*shown - fall).clamp(Level::MIN_DB, Level::MAX_DB);
            }
        }
    }

    pub fn report(&self) {
        let slots = || self.status.inputs.iter().chain(&self.status.buses);
        println!("{}", self.timing.report());
        println!(
            "audio glitches: {}, clock: {}",
            slots().map(|s| s.glitches).sum::<u64>(),
            self.status.master.map_or("computer".into(), bus_name)
        );
    }

    fn nudge(&mut self, fader: Fader, by: f32, cx: &mut Context<Self>) {
        let level = fader.level(self.controls());
        level.set_db(level.db() + by);
        cx.notify();
    }

    fn drag_to(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let moved = f32::from(drag.from - e.position.y) / (TRAVEL - KNOB);
        drag.fader.level(self.controls()).set_db(decibels(drag.position + moved));
        cx.notify();
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        text: impl Into<SharedString>,
        label: String,
        on: Option<u32>,
        press: impl Fn(&Controls) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = id.into();
        let selector = id.to_string();
        div()
            .id(id)
            .debug_selector(move || selector)
            .role(Role::Switch)
            .aria_label(label)
            .aria_toggled(if on.is_some() { Toggled::True } else { Toggled::False })
            .focusable()
            .tab_stop(true)
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .h(px(22.))
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .cursor_pointer()
            .text_size(px(11.))
            .bg(rgb(on.unwrap_or(LINE)))
            .text_color(rgb(if on.is_some() { 0xffffff } else { FAINT }))
            .hover(|s| s.opacity(0.85))
            .on_click(cx.listener(move |this, _, _, cx| {
                press(this.controls());
                cx.notify();
            }))
            .child(text.into())
            .into_any_element()
    }

    fn fader(&self, fader: Fader, cx: &mut Context<Self>) -> impl IntoElement {
        let level = fader.level(self.controls());
        let (db, muted) = (level.db(), level.mute.load(Relaxed));
        let top = (1.0 - position(db)) * (TRAVEL - KNOB);
        let zero = (1.0 - position(0.0)) * (TRAVEL - KNOB) + KNOB / 2.0;
        let id = SharedString::from(format!("fader-{}", fader.index()));
        let selector = id.to_string();
        let (up, down) = (cx.entity().downgrade(), cx.entity().downgrade());
        div()
            .id(id)
            .debug_selector(move || selector)
            .role(Role::Slider)
            .aria_label(format!("{} level", fader.label()))
            .aria_numeric_value(db as f64)
            .aria_min_numeric_value(Level::MIN_DB as f64)
            .aria_max_numeric_value(Level::MAX_DB as f64)
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = up.update(cx, |this, cx| this.nudge(fader, 1.0, cx));
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = down.update(cx, |this, cx| this.nudge(fader, -1.0, cx));
            })
            .focusable()
            .tab_stop(true)
            .relative()
            .w(px(34.))
            .h(px(TRAVEL))
            .rounded(px(4.))
            .cursor_pointer()
            .focus_visible(|s| s.bg(rgb(LINE)))
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| match e.keystroke.key.as_str() {
                "up" => this.nudge(fader, 1.0, cx),
                "down" => this.nudge(fader, -1.0, cx),
                _ => {}
            }))
            .on_scroll(cx.listener(move |this, e: &ScrollEvent, _, cx| {
                let lines = f32::from(e.delta.pixel_delta(px(20.)).y) / 20.0;
                this.nudge(fader, lines * 0.5, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    let level = fader.level(this.controls());
                    if e.click_count == 2 {
                        level.set_db(0.0);
                        this.drag = None;
                    } else {
                        let position = position(level.db());
                        this.drag = Some(Drag { fader, from: e.position.y, position });
                    }
                    cx.notify();
                }),
            )
            // the path, a mark at 0 dB, and the knob
            .child(div().absolute().left(px(15.)).top_0().w(px(4.)).h_full().rounded(px(2.)).bg(rgb(BACKGROUND)))
            .child(div().absolute().left(px(4.)).top(px(zero - 0.5)).w(px(26.)).h(px(1.)).bg(rgb(FAINT)))
            .child(
                div()
                    .absolute()
                    .left(px(3.))
                    .top(px(top))
                    .w(px(28.))
                    .h(px(KNOB))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgb(BACKGROUND))
                    .bg(rgb(if muted { 0x6d7380 } else { 0xc9ced8 }))
                    .flex()
                    .items_center()
                    .child(div().w_full().h(px(2.)).bg(rgb(BACKGROUND))),
            )
    }

    fn meter(&self, fader: Fader) -> impl IntoElement {
        let shown = self.meters[fader.index()];
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let width = (bounds.size.width - px(2.)) / 2.0;
                // on the fader's scale, so that both can be compared
                let y = |db: f32| bounds.size.height * (1.0 - position(db));
                for (c, db) in shown.into_iter().enumerate() {
                    let x = bounds.origin.x + (width + px(2.)) * c as f32;
                    let mut bar = |from: f32, to: f32, colour: u32| {
                        let top = bounds.origin.y + y(to);
                        let bar = gpui::Bounds::new(point(x, top), size(width, y(from) - y(to)));
                        window.paint_quad(fill(bar, rgb(colour)));
                    };
                    bar(Level::MIN_DB, Level::MAX_DB, BACKGROUND);
                    for (from, to, colour) in
                        [(Level::MIN_DB, -18.0, 0x2f9e6e), (-18.0, -3.0, 0xd9a13b), (-3.0, Level::MAX_DB, 0xd9483b)]
                    {
                        if db > from {
                            bar(from, db.min(to), colour);
                        }
                    }
                }
            },
        )
        .w(px(14.))
        .h(px(TRAVEL))
    }

    fn strip(&self, fader: Fader, slot: &SlotStatus, cx: &mut Context<Self>) -> impl IntoElement {
        let controls = self.controls().clone();
        let level = fader.level(&controls);
        let db = level.db();
        let muted = level.mute.load(Relaxed);
        let (name, state, problem) = describe(slot);
        let title = match fader {
            Fader::Input(i) => format!("{}", i + 1),
            Fader::Bus(b) => bus_name(b),
        };
        let n = fader.index();
        let mute = self.button(
            format!("mute-{n}"),
            "Mute",
            format!("Mute {}", fader.label()),
            muted.then_some(MUTED),
            move |c| toggle(&fader.level(c).mute),
            cx,
        );
        let mut buttons = div().flex().gap(px(4.)).w_full().child(mute);
        let mut routes = None;
        if let Fader::Input(i) = fader {
            let solo = controls.inputs[i].solo.load(Relaxed).then_some(SOLOED);
            let label = format!("Solo {}", fader.label());
            buttons = buttons.child(self.button(
                format!("solo-{n}"),
                "Solo",
                label,
                solo,
                move |c| toggle(&c.inputs[i].solo),
                cx,
            ));
            let mut rows = div().flex().flex_col().gap(px(4.)).w_full();
            for row in 0..2 {
                let mut line = div().flex().gap(px(4.)).w_full();
                for b in row * 4..(row + 1) * 4 {
                    let on = controls.inputs[i].routed(b).then_some(ROUTED);
                    line = line.child(self.button(
                        format!("route-{i}-{b}"),
                        bus_name(b),
                        format!("{} to {}", fader.label(), bus_name(b)),
                        on,
                        move |c| c.inputs[i].route(b, !c.inputs[i].routed(b)),
                        cx,
                    ));
                }
                rows = rows.child(line);
            }
            routes = Some(rows);
        }
        let shown = if db <= Level::MIN_DB { "Off".to_owned() } else { format!("{db:+.1} dB") };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(8.))
            .p(px(6.))
            .rounded(px(6.))
            .bg(rgb(PANEL))
            .when(slot.unused, |s| s.opacity(0.55))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(div().text_size(px(13.)).child(title))
                    .child(div().text_size(px(11.)).truncate().child(name))
                    .child(
                        div()
                            .text_size(px(10.))
                            .h(px(14.))
                            .truncate()
                            .text_color(rgb(if problem { 0xf08a80 } else { FAINT }))
                            .child(state),
                    ),
            )
            .children(routes)
            .child(div().flex().gap(px(4.)).child(self.fader(fader, cx)).child(self.meter(fader)))
            .child(div().text_size(px(11.)).whitespace_nowrap().child(shown))
            .child(buttons)
    }
}

impl Render for Mixer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update();
        window.request_animation_frame();
        let status = self.status.clone();
        let inputs: Vec<_> =
            (0..INPUTS).map(|i| self.strip(Fader::Input(i), &status.inputs[i], cx).into_any_element()).collect();
        let buses: Vec<_> =
            (0..BUSES).map(|b| self.strip(Fader::Bus(b), &status.buses[b], cx).into_any_element()).collect();
        // While a fader is held, the mouse may be anywhere, even outside the window
        let mixer = cx.entity().downgrade();
        let follow = self.drag.is_some().then(|| {
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    let moved = mixer.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture {
                            let _ = moved.update(cx, |this, cx| this.drag_to(e, cx));
                        }
                    });
                    window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture {
                            let _ = mixer.update(cx, |this, _| this.drag = None);
                        }
                    });
                },
            )
            .absolute()
            .size_0()
        });
        let section = |title: &'static str, strips: Vec<AnyElement>, width: f32| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .flex_basis(gpui::relative(width))
                .min_w_0()
                .child(div().text_size(px(12.)).text_color(rgb(FAINT)).child(title))
                .child(div().flex().flex_1().gap(px(6.)).children(strips))
        };
        div()
            .id("mixer")
            .role(Role::Application)
            .aria_label("Busmix")
            .size_full()
            .flex()
            .gap(px(16.))
            .p(px(12.))
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .children(follow)
            .child(section("Inputs", inputs, 0.56))
            .child(section("Buses", buses, 0.44))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use busmix_io::Config;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext) -> (Arc<Controls>, &mut VisualTestContext) {
        let config = Config::parse("[[input]]\nsource = { tone = 440.0 }\nto = [\"A1\"]").unwrap();
        let session = Session::start(&config).unwrap();
        let (view, cx) = cx.add_window_view(|_, _| Mixer::new(session));
        cx.simulate_resize(size(px(1180.), px(720.)));
        let controls = view.read_with(cx, |m, _| m.controls().clone());
        (controls, cx)
    }

    #[gpui::test]
    fn buttons_reach_the_engine(cx: &mut TestAppContext) {
        let (controls, cx) = open(cx);
        let mut click = |name: &'static str| {
            let bounds = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}"));
            cx.simulate_click(bounds.center(), Modifiers::none());
        };
        assert!(controls.inputs[0].routed(0));
        click("route-0-0");
        click("route-0-6");
        assert!(!controls.inputs[0].routed(0) && controls.inputs[0].routed(6));
        click("mute-0");
        click("solo-0");
        click("mute-9");
        assert!(controls.inputs[0].level.mute.load(Relaxed) && controls.inputs[0].solo.load(Relaxed));
        assert!(controls.buses[1].level.mute.load(Relaxed));
        click("mute-0");
        assert!(!controls.inputs[0].level.mute.load(Relaxed));
    }

    #[gpui::test]
    fn faders_follow_the_mouse(cx: &mut TestAppContext) {
        let (controls, cx) = open(cx);
        let bounds = cx.debug_bounds("fader-0").unwrap();
        let from = bounds.center();
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        // out of the fader sideways: it stays taken
        cx.simulate_mouse_move(point(from.x + px(200.), from.y + px(50.)), MouseButton::Left, Modifiers::none());
        let db = controls.inputs[0].level.db();
        assert!((-25.0..-8.0).contains(&db), "{db}");
        cx.simulate_mouse_move(point(from.x, from.y + px(900.)), MouseButton::Left, Modifiers::none());
        assert_eq!(controls.inputs[0].level.db(), Level::MIN_DB);
        cx.simulate_mouse_move(point(from.x, from.y - px(900.)), MouseButton::Left, Modifiers::none());
        assert!((controls.inputs[0].level.db() - Level::MAX_DB).abs() < 0.01);
        cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(from, None, Modifiers::none());
        assert!((controls.inputs[0].level.db() - Level::MAX_DB).abs() < 0.01, "released");
    }

    #[test]
    fn fader_positions_and_levels_match() {
        for db in [-60.0, -40.0, -12.0, 0.0, 6.0, 12.0] {
            assert!((decibels(position(db)) - db).abs() < 0.01);
        }
    }
}

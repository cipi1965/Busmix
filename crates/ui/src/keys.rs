//! The window with what keys and MIDI devices do, from the design (FigCraft, "Scenes, controls, undo and presets").

use crate::effects::{CROSS, drawn_switch};
use crate::hotkeys::{self, Hotkeys};
use crate::look::*;
use crate::mixer::Mixer;
use crate::options::EDGE;
use crate::remote::small;
use crate::strips::icon;
use busmix_io::{Control, Does};
use gpui::{
    AnyElement, AnyWindowHandle, Context, Div, Entity, FocusHandle, FontWeight, KeyDownEvent, Keystroke, MouseButton,
    MouseDownEvent, Role, Subscription, TitlebarOptions, Window, WindowBounds, WindowOptions, deferred, div, point,
    prelude::*, px, rgb, size,
};
use std::sync::Arc;

const SIZE: (f32, f32) = (760.0, 452.0);
const BAR: f32 = if cfg!(target_os = "macos") { 36.0 } else { 0.0 };
const KEY_WIDTH: f32 = 154.0;
const MIDI_WIDTH: f32 = 210.0;
const ROW: f32 = 24.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Learns {
    /// The control at this place gets the next key
    Key(usize),
    /// Or the next thing on a MIDI device
    Midi(usize),
}

pub struct Keys {
    /// None if they aren't to work, as for a demo beside the mixer
    hotkeys: Option<Hotkeys>,
    /// Those that are taken from the system now
    set: Vec<String>,
    pub window: Option<AnyWindowHandle>,
    opening: bool,
    bounds: Option<WindowBounds>,
    focus: FocusHandle,
    pub learns: Option<Learns>,
    /// Hears keys before anything else does, while one is learned
    listens: Option<Subscription>,
    /// Why the last key wasn't taken
    wrong: Option<(usize, &'static str)>,
    /// What can be added is shown
    adds: bool,
    /// Devices that seem to be there
    #[cfg(feature = "pictures")]
    pretend: Vec<busmix_io::MidiDevice>,
}

impl Keys {
    pub fn new(cx: &mut Context<Mixer>) -> Self {
        Self {
            hotkeys: None,
            set: vec![],
            window: None,
            opening: false,
            bounds: None,
            focus: cx.focus_handle(),
            learns: None,
            listens: None,
            wrong: None,
            adds: false,
            #[cfg(feature = "pictures")]
            pretend: vec![],
        }
    }
}

#[cfg(feature = "pictures")]
impl Keys {
    pub fn pretend(&mut self, picture: &str) {
        self.pretend = vec![busmix_io::MidiDevice { name: "nanoKONTROL2".into(), listens: true }];
        self.learns = (picture == "keys").then_some(Learns::Midi(3));
        self.adds = picture == "keys-add";
    }
}

/// The window with them
pub struct Shown(Entity<Mixer>);

impl Render for Shown {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        self.0.update(cx, |mixer, cx| mixer.draw_keys(cx))
    }
}

fn title_bar() -> impl IntoElement {
    div()
        .id("keys-title")
        .flex_none()
        .h(px(BAR))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(TITLE_BAR))
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .on_mouse_down(MouseButton::Left, |e, window, _| {
            if e.click_count == 2 { window.titlebar_double_click() } else { window.start_window_move() }
        })
        .child("Keys and MIDI")
}

impl Mixer {
    /// Keys work in every application from now on, and MIDI devices are listened to.
    pub fn start_controls(&mut self) {
        let session = Arc::downgrade(&self.session);
        self.keys.hotkeys = Some(Hotkeys::new(move |key, down| {
            let Some(session) = session.upgrade() else { return };
            let layout = session.layout();
            for control in layout.controls.iter().filter(|c| c.key.as_deref() == Some(key)) {
                // the one who pressed it may not even see the mixer
                let _ = session.press(&control.does, down);
            }
        }));
        self.session.start_midi();
        self.sync_keys();
    }
    pub fn stop_controls(&mut self) {
        self.keys.hotkeys = None;
        self.session.stop_midi();
    }
    /// Takes the keys from the system that the setup has now.
    pub fn sync_keys(&mut self) {
        let Some(hotkeys) = &mut self.keys.hotkeys else { return };
        let mut keys: Vec<_> = self.session.layout().controls.iter().filter_map(|c| c.key.clone()).collect();
        if let Some(Learns::Key(_)) = self.keys.learns {
            // so that the window gets them
            keys.clear();
        }
        keys.sort();
        keys.dedup();
        if keys != self.keys.set {
            hotkeys.set(keys.clone());
            self.keys.set = keys;
        }
    }

    pub fn keys_summary(&self) -> String {
        match self.layout.controls.len() {
            0 => "Keys and MIDI".into(),
            n => format!("Keys and MIDI: {n}"),
        }
    }

    /// Changes them as a step of its own.
    fn change_controls(&mut self, change: impl FnOnce(&mut Vec<Control>), cx: &mut Context<Self>) {
        let mut controls = self.session.layout().controls.clone();
        change(&mut controls);
        self.session.begin();
        self.session.set_controls(controls);
        self.session.end(None);
        self.touched = None;
        self.layout = self.session.layout();
        self.sync_keys();
        cx.notify();
    }

    pub fn learn(&mut self, what: Option<Learns>, cx: &mut Context<Self>) {
        (self.keys.learns, self.keys.wrong) = (what, None);
        self.session.learn_midi(matches!(what, Some(Learns::Midi(_))));
        self.keys.listens = what.map(|_| {
            let mixer = cx.entity().downgrade();
            cx.intercept_keystrokes(move |e, window, cx| {
                let handle = window.window_handle();
                let heard =
                    mixer.update(cx, |this, cx| this.keys.window == Some(handle) && this.learn_key(&e.keystroke, cx));
                if heard.unwrap_or(false) {
                    cx.stop_propagation();
                }
            })
        });
        self.sync_keys();
        cx.notify();
    }
    /// Whether the key was for this
    fn learn_key(&mut self, key: &Keystroke, cx: &mut Context<Self>) -> bool {
        let (at, midi) = match self.keys.learns {
            Some(Learns::Key(at)) => (at, false),
            Some(Learns::Midi(at)) => (at, true),
            None => return false,
        };
        let plain = !key.modifiers.modified();
        match key.key.as_str() {
            "escape" if plain => self.learn(None, cx),
            "backspace" | "delete" if plain => {
                self.learn(None, cx);
                let clear = |c: &mut Control| if midi { c.midi = None } else { c.key = None };
                self.change_controls(|all| all.get_mut(at).into_iter().for_each(clear), cx);
            }
            "tab" => {
                self.learn(None, cx);
                return false;
            }
            _ if midi => return false,
            _ => match hotkeys::of(key) {
                Some(key) => {
                    self.learn(None, cx);
                    self.change_controls(|all| all.get_mut(at).into_iter().for_each(|c| c.key = Some(key.clone())), cx);
                }
                None => {
                    let why = if cfg!(target_os = "macos") {
                        "Use it with ⌃, ⌥ or ⌘, or use a function key."
                    } else {
                        "Use it with Ctrl, Alt or Win, or use a function key."
                    };
                    self.keys.wrong = Some((at, why));
                    cx.notify();
                }
            },
        }
        true
    }

    /// Before each frame of its window
    fn update_keys(&mut self, cx: &mut Context<Self>) {
        self.layout = self.session.layout();
        self.settle();
        let there = self.layout.controls.len();
        if let Some(Learns::Key(at) | Learns::Midi(at)) = self.keys.learns
            && at >= there
        {
            self.learn(None, cx);
        }
        if let Some(Learns::Midi(at)) = self.keys.learns
            && let Some(midi) = self.session.learned_midi()
        {
            self.learn(None, cx);
            self.change_controls(|all| all[at].midi = Some(midi), cx);
        }
        self.sync_keys();
    }

    pub fn open_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        if let Some(keys) = self.keys.window {
            cx.defer(move |cx| {
                let _ = keys.update(cx, |_, window, _| window.activate_window());
            });
            return;
        }
        if std::mem::replace(&mut self.keys.opening, true) {
            return;
        }
        let first = || WindowBounds::centered(None, size(px(SIZE.0), px(SIZE.1)), cx);
        let options = WindowOptions {
            window_bounds: Some(self.keys.bounds.unwrap_or_else(first)),
            window_min_size: Some(size(px(SIZE.0), px(300.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Keys and MIDI".into()),
                appears_transparent: cfg!(target_os = "macos"),
                traffic_light_position: Some(point(px(14.), px(12.))),
            }),
            ..Default::default()
        };
        let mixer = cx.entity();
        let opened = cx.open_window(options, move |window, cx| {
            let view = cx.new(|_| Shown(mixer.clone()));
            mixer.update(cx, |mixer, cx| mixer.keys_in(&view, window, cx));
            view
        });
        cx.spawn(async move |this, cx| {
            let Err(e) = opened.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.keys.opening = false;
                this.problem = Some(format!("keys and MIDI have no window: {e}"));
                cx.notify();
            });
        })
        .detach();
    }
    fn keys_in(&mut self, view: &Entity<Shown>, window: &mut Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        (self.keys.window, self.keys.opening, self.keys.adds) = (Some(handle), false, false);
        cx.on_focus_lost(window, |this, window, cx| window.focus(&this.keys.focus.clone(), cx)).detach();
        let bounds = |this: &mut Self, window: &mut Window, _: &mut Context<Self>| {
            this.keys.bounds = Some(window.window_bounds());
        };
        cx.observe_window_bounds(window, bounds).detach();
        // a key that's pressed elsewhere isn't for this
        cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() && matches!(this.keys.learns, Some(Learns::Key(_))) {
                this.learn(None, cx);
            }
        })
        .detach();
        cx.observe_release(view, move |this, _, cx| {
            if this.keys.window == Some(handle) {
                this.keys.window = None;
                this.learn(None, cx);
            }
        })
        .detach();
        window.focus(&self.keys.focus, cx);
    }
    pub fn close_keys(&mut self, cx: &mut Context<Self>) {
        if let Some(keys) = self.keys.window.take() {
            self.learn(None, cx);
            // it may be what's asking
            cx.defer(move |cx| {
                let _ = keys.update(cx, |_, window, _| window.remove_window());
            });
        }
    }

    fn key_in_keys(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match e.keystroke.key.as_str() {
            "tab" if e.keystroke.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            "down" if self.keys.adds => window.focus_next(cx),
            "up" if self.keys.adds => window.focus_prev(cx),
            "escape" if self.keys.adds => self.show_adds(false, window, cx),
            "escape" => self.close_keys(cx),
            _ => return,
        }
        cx.stop_propagation();
    }
    fn show_adds(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.learn(None, cx);
        self.keys.adds = on;
        window.focus(&self.keys.focus.clone(), cx);
        cx.notify();
    }

    fn learner(
        &self,
        what: Learns,
        (shown, wrong): (Option<String>, bool),
        label: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (id, width, asks) = match what {
            Learns::Key(at) => (format!("control-key-{at}"), KEY_WIDTH, "Press the keys…"),
            Learns::Midi(at) => (format!("control-midi-{at}"), MIDI_WIDTH, "Press or move it on the device…"),
        };
        let learning = self.keys.learns == Some(what);
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.learn(if learning { None } else { Some(what) }, cx);
        };
        let colour = match &shown {
            _ if learning => SOLOED.0,
            None => OFF,
            Some(_) if wrong => PROBLEM,
            Some(_) => TEXT,
        };
        let said = if learning { asks.into() } else { shown.unwrap_or_else(|| "Learn".into()) };
        self.pressable(id, Role::Button, format!("{label}: {said}"), press, cx)
            .flex_none()
            .w(px(width))
            .h(px(ROW))
            .px(px(7.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(if learning { SOLOED.0 } else { TRACK }))
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .hover(|s| s.opacity(0.85))
            .bg(rgb(TRACK))
            .text_size(px(11.))
            .text_color(rgb(colour))
            .child(div().min_w_0().truncate().child(said))
            .into_any_element()
    }

    fn control_row(&self, at: usize, control: &Control, cx: &mut Context<Self>) -> Div {
        let does = control.does.text(&self.layout);
        let hotkeys = self.keys.hotkeys.as_ref();
        let key = match (&control.does, &control.key) {
            // a knob or a fader is needed for it
            (Does::Level(_), _) => {
                let none = div().flex_none().w(px(KEY_WIDTH)).px(px(8.)).text_size(px(11.)).text_color(rgb(OFF));
                (none.child("Only with MIDI").into_any_element(), false)
            }
            (_, key) => {
                let taken = key.as_ref().is_some_and(|k| hotkeys.is_some_and(|h| h.is_taken(k)));
                let shown = (key.as_ref().map(|k| hotkeys::text(k)), taken);
                (self.learner(Learns::Key(at), shown, format!("Key for {does}"), cx), taken)
            }
        };
        let (key, taken) = key;
        let midi = (control.midi.as_ref().map(|m| m.text()), false);
        let midi = self.learner(Learns::Midi(at), midi, format!("MIDI for {does}"), cx);
        let remove = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.learn(None, cx);
            this.change_controls(|all| _ = (at < all.len()).then(|| all.remove(at)), cx);
        };
        let remove = self
            .pressable(format!("control-remove-{at}"), Role::Button, format!("Remove {does}"), remove, cx)
            .flex_none()
            .size(px(ROW))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .hover(|s| s.bg(rgb(HIGHLIGHT)))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .child(icon(8., SECONDARY, CROSS));
        let wrong = self.keys.wrong.filter(|(wrong, _)| *wrong == at).map(|(_, why)| why);
        let wrong = wrong.or(taken.then_some("Another app uses this key. Choose another one."));
        let after = (MIDI_WIDTH + 2.0 * 16.0 + ROW, KEY_WIDTH);
        let wrong = wrong.map(|why| {
            let wrong = div().h(px(20.)).flex().items_center().justify_end();
            wrong.child(small(why, PROBLEM).w(px(after.0 + after.1)))
        });
        let row = div().flex().items_center().gap(px(16.));
        let row = row.child(div().flex_1().min_w_0().truncate().child(does)).child(key).child(midi).child(remove);
        div().flex_none().flex().flex_col().child(row).children(wrong)
    }

    /// Everything a control can do, by strip
    fn offers(&self) -> Vec<(String, Vec<(String, Does)>)> {
        let layout = &self.layout;
        let inputs = layout.inputs.iter().map(|i| (&i.id, &i.name, true, false));
        let buses = layout.buses.iter().map(|b| (&b.id, &b.name, false, b.recorder.is_some()));
        let mut all: Vec<_> = inputs
            .chain(buses)
            .map(|(id, name, input, recorder)| {
                let id = || id.clone();
                let mut offers = vec![];
                let mut offer = |text: &str, does| offers.push((text.to_owned(), does));
                if recorder {
                    offer("Record", Does::Record(id()));
                }
                offer("Mute", Does::Mute(id()));
                offer("Is heard while held", Does::Heard(id()));
                offer("Is silent while held", Does::Silent(id()));
                if input {
                    offer("Solo", Does::Solo(id()));
                }
                offer("Level", Does::Level(id()));
                offer("Louder", Does::Louder(id()));
                offer("Quieter", Does::Quieter(id()));
                for bus in layout.buses.iter().filter(|b| b.id != id()) {
                    offer(&format!("Goes to {}", bus.name), Does::Send(id(), bus.id.clone()));
                }
                (name.clone(), offers)
            })
            .collect();
        if !layout.scenes.is_empty() {
            let scenes = layout.scenes.iter().map(|s| (s.name.clone(), Does::Scene(s.id.clone())));
            all.push(("Scenes".into(), scenes.chain([("Next scene".into(), Does::NextScene)]).collect()));
        }
        all
    }
    fn adds_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = vec![];
        for (part, (name, offers)) in self.offers().into_iter().enumerate() {
            if part > 0 {
                rows.push(crate::plugins::line().my(px(5.)).into_any_element());
            }
            let title = div().flex_none().px(px(8.)).pt(px(5.)).pb(px(5.));
            rows.push(title.child(small(name.clone(), SECONDARY)).into_any_element());
            for (at, (text, does)) in offers.into_iter().enumerate() {
                let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.show_adds(false, window, cx);
                    let does = does.clone();
                    this.change_controls(|all| all.push(Control { does, key: None, midi: None }), cx);
                };
                let row = self
                    .pressable(format!("offer-{part}-{at}"), Role::MenuItem, format!("{name}: {text}"), press, cx)
                    .flex_none()
                    .h(px(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .hover(|s| s.bg(rgb(HIGHLIGHT)))
                    .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                    .child(div().min_w_0().truncate().child(text));
                rows.push(row.into_any_element());
            }
        }
        if rows.is_empty() {
            rows.push(div().p(px(8.)).text_color(rgb(SECONDARY)).child("There are no strips").into_any_element());
        }
        let list = div()
            .id("offers")
            .role(Role::Menu)
            .aria_label("What to add")
            .occlude()
            .absolute()
            .top(px(BAR + 12.))
            .bottom(px(12.))
            .left(px(EDGE + 128.))
            .w(px(260.))
            .p(px(5.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .shadow_lg()
            .bg(rgb(POPUP))
            .children(rows);
        deferred(list).with_priority(2).into_any_element()
    }

    fn midi_list(&self, cx: &mut Context<Self>) -> Div {
        #[cfg(feature = "pictures")]
        let there = self.keys.pretend.clone();
        #[cfg(not(feature = "pictures"))]
        let there = self.session.midi_devices();
        let sends_back = &self.layout.midi.sends_back;
        let mut names: Vec<_> = there.iter().map(|d| d.name.clone()).collect();
        // also those that will come back
        let wanted = self.layout.controls.iter().filter_map(|c| Some(c.midi.as_ref()?.device.clone()));
        for name in wanted.chain(sends_back.iter().cloned()) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let none = names.is_empty();
        let rows = names.into_iter().enumerate().map(|(at, name)| {
            let device = there.iter().find(|d| d.name == name);
            let on = sends_back.contains(&name);
            let wanted = name.clone();
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.session.set_sends_back(&wanted, !on);
                this.layout = this.session.layout();
                cx.notify();
            };
            // one that only talks has nothing to light
            let can = on || device.is_none_or(|d| d.listens);
            let label = format!("{name}: sends back");
            let switch = can
                .then(|| drawn_switch(self.pressable(format!("sends-back-{at}"), Role::Switch, label, press, cx), on));
            let state = if device.is_some() { "connected" } else { "not connected" };
            let state = small(state, SECONDARY).flex_none().w(px(KEY_WIDTH + MIDI_WIDTH + ROW + 32.));
            let state = state.flex().items_center().justify_between().child(div()).children(switch);
            let row = div().flex_none().h(px(26.)).flex().items_center().gap(px(16.));
            row.child(div().flex_1().min_w_0().truncate().child(name)).child(state)
        });
        let rows: Vec<_> = rows.collect();
        let head = div().flex().items_center().justify_between();
        let head = head.child(div().font_weight(FontWeight::SEMIBOLD).child("MIDI devices"));
        let head = head.children((!none).then(|| small("Sends back", SECONDARY)));
        let about = if none {
            "None is connected. One that's connected later is found by itself."
        } else {
            "Every MIDI device is listened to. Sending back lights its buttons and moves motor faders as the mixer changes."
        };
        let about = small(about, SECONDARY).pt(px(10.)).line_height(px(14.));
        div().flex_none().flex().flex_col().gap(px(2.)).child(head).children(rows).child(about)
    }

    fn draw_keys(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.update_keys(cx);
        let controls = self.layout.controls.clone();
        let rows: Vec<_> = controls.iter().enumerate().map(|(at, c)| self.control_row(at, c, cx)).collect();
        let head = |text: &'static str| small(text, SECONDARY).flex_none();
        let heads = div().flex_none().pb(px(8.)).flex().gap(px(16.)).border_b_1().border_color(rgb(LINE));
        let heads = heads
            .child(head("What it does").flex_1())
            .child(head("Key, in every app").w(px(KEY_WIDTH)))
            .child(head("MIDI").w(px(MIDI_WIDTH)))
            .child(div().w(px(ROW)));
        let add = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.show_adds(!this.keys.adds, window, cx);
        };
        let add = self
            .pressable("control-add".into(), Role::Button, "Add what a key or MIDI does".into(), add, cx)
            .flex_none()
            .w(px(120.))
            .h(px(ROW))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(HIGHLIGHT))
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .hover(|s| s.opacity(0.85))
            .bg(rgb(HIGHLIGHT))
            .text_size(px(11.))
            .child("+ Add");
        let list = self.keys.adds.then(|| {
            let close = cx.listener(|this, _: &MouseDownEvent, window, cx| this.show_adds(false, window, cx));
            let cover = div().id("keys-cover").absolute().top_0().left_0().size_full().occlude();
            let cover = deferred(cover.on_mouse_down(MouseButton::Left, close)).with_priority(1);
            [cover.into_any_element(), self.adds_list(cx)]
        });
        let rows = div()
            .id("controls")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pt(px(9.))
            .pb(px(9.))
            .children(rows)
            .child(div().pt(px(6.)).child(add));
        div()
            .id("keys")
            .role(Role::Dialog)
            .aria_label("Keys and MIDI")
            .track_focus(&self.keys.focus)
            .on_key_down(cx.listener(Self::key_in_keys))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(POPUP))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .line_height(px(16.))
            .child(self.watch(cx))
            .children(cfg!(target_os = "macos").then(title_bar))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .px(px(EDGE))
                    .pt(px(16.))
                    .pb(px(20.))
                    .child(heads)
                    .child(rows)
                    .child(div().flex_none().h(px(1.)).mb(px(14.)).bg(rgb(LINE)))
                    .child(self.midi_list(cx)),
            )
            .children(list.into_iter().flatten())
            .into_any_element()
    }
}

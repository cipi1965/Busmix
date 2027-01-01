//! Undo and redo: what a person does in the windows, step by step, from the design (FigCraft, "Scenes, controls, undo
//! and presets"). What a step changed is found out by comparing the setup before and after it.

use crate::look::*;
use crate::mixer::Mixer;
use crate::{Redo, Undo};
use gpui::{
    Bounds, Context, DispatchPhase, Div, IntoElement, KeyDownEvent, MouseDownEvent, Render, Role, ScrollEvent,
    Stateful, Window, canvas, div, prelude::*, px, rgb,
};
use std::time::{Duration, Instant};

/// How long after the last click or key a step is over. Keys that are held start to repeat in that time.
pub const CLICK: Duration = Duration::from_millis(150);
const KEYS: Duration = Duration::from_millis(600);

/// What's said when the mouse rests on something
pub struct Tip(pub String);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .bg(rgb(POPUP))
            .text_color(rgb(TEXT))
            .text_size(px(11.))
            .child(self.0.clone())
    }
}

impl Mixer {
    /// Somebody begins to do something, or goes on with that. With `anew`, what came before is a step of its own.
    pub fn touch(&mut self, anew: bool, over: Duration) {
        if anew || self.touched.is_none() {
            self.session.begin();
        }
        self.touched = Some(Instant::now() + over);
    }
    /// The same for a press that isn't from the mouse
    pub fn touch_key(&mut self) {
        self.touch(false, KEYS);
    }
    /// Ends a step when nothing more happens.
    pub fn settle(&mut self) {
        if self.drag.is_none() && self.touched.is_some_and(|t| Instant::now() >= t) {
            self.touched = None;
            self.session.end(None);
        }
    }

    pub fn undo(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.is_some() {
            return;
        }
        // what it's about may be gone
        if self.has_options(window) {
            let tab = self.options.as_ref().and_then(|m| m.list.tab()).map(|(_, tab)| tab);
            tab.into_iter().for_each(|tab| self.show_options(tab, window, cx));
        } else if self.keys.window != Some(window.window_handle()) {
            self.close_menu(window, cx);
        }
        self.touched = None;
        self.problem = if redo { self.session.redo() } else { self.session.undo() }.err();
        self.sync_keys();
        cx.notify();
    }

    /// Sees what's pressed and scrolled before what's under the mouse does.
    pub fn watch(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mixer = cx.entity().downgrade();
        let listen = move |_: Bounds<gpui::Pixels>, (), window: &mut Window, _: &mut gpui::App| {
            let (pressed, scrolled) = (mixer.clone(), mixer.clone());
            window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = pressed.update(cx, |this, _| this.touch(true, CLICK));
                }
            });
            window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = scrolled.update(cx, |this, _| this.touch_key());
                }
            });
            window.on_key_event(move |_: &KeyDownEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = mixer.update(cx, |this, _| this.touch_key());
                }
            });
        };
        canvas(|_, _, _| (), listen).absolute().size_0()
    }

    /// Both buttons at the bottom of the window
    pub fn step_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let buttons = self.session.steps().into_iter().zip([("undo", "Undo", false), ("redo", "Redo", true)]);
        let buttons: Vec<_> = buttons
            .map(|(step, (id, name, redo))| {
                let press =
                    move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| this.undo(redo, window, cx);
                let label = step.as_ref().map_or(format!("{name}: nothing"), |s| format!("{name}: {s}"));
                let keys = match (cfg!(target_os = "macos"), redo) {
                    (true, false) => "⌘Z",
                    (true, true) => "⇧⌘Z",
                    (false, false) => "Ctrl+Z",
                    (false, true) => "Ctrl+Y",
                };
                let tip = step.as_ref().map(|s| format!("{name} “{s}”  {keys}"));
                self.pressable(id.into(), Role::Button, label, press, cx)
                    .flex_none()
                    .h(px(21.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .bg(rgb(BUTTON))
                    .hover(|s| s.bg(rgb(HIGHLIGHT)))
                    .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                    .text_color(rgb(if step.is_some() { TEXT } else { OFF }))
                    .when_some(tip, |d, tip| d.tooltip(move |_, cx| cx.new(|_| Tip(tip.clone())).into()))
                    .child(name)
            })
            .collect();
        div().flex_none().flex().gap(px(8.)).children(buttons)
    }

    /// What shortcuts and the Mac's menus do in a window
    pub fn actions(&self, what: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        let [undo, redo] = self.session.steps().map(|s| s.is_some());
        // one that isn't over yet can be undone too
        let what = what.when(undo || self.touched.is_some(), |d| {
            d.on_action(cx.listener(|this, _: &Undo, window, cx| this.undo(false, window, cx)))
        });
        let what =
            what.when(redo, |d| d.on_action(cx.listener(|this, _: &Redo, window, cx| this.undo(true, window, cx))));
        #[cfg(target_os = "macos")]
        let what = self.menu_actions(what, cx);
        what
    }
}

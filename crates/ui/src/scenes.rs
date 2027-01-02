//! The panel behind Scene: the scenes to choose from, and what one of them sets. From the design (FigCraft, "Scenes,
//! controls, undo and presets").

use crate::effects::drawn_switch;
use crate::field::{Ended, Field};
use crate::hotkeys;
use crate::look::*;
use crate::mixer::Mixer;
use crate::plugins::line;
use crate::remote::{foot_panel, part, small};
use crate::strips::{BACK, ONWARD, TICK, icon};
use busmix_io::{Does, Scene};
use gpui::{
    AnyElement, Context, Div, Entity, FocusHandle, FontWeight, IntoElement, Role, Stateful, Window, div, prelude::*,
    px, rgb,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Seconds to choose from
const FADES: [f32; 5] = [0.0, 1.0, 3.0, 5.0, 10.0];
/// How often it's looked whether the mixer is still as the scene has it
const LOOK: Duration = Duration::from_millis(250);

#[derive(Default)]
pub struct Scenes {
    /// The one whose settings are shown, by ID
    pub open: Option<String>,
    /// What's typed as its name
    pub naming: Option<Entity<Field>>,
    /// Whether the mixer isn't any more as the chosen one has it
    pub changed: bool,
    looked: Option<Instant>,
}

/// A button as wide as its place
pub fn wide(button: Stateful<Div>, main: bool) -> Stateful<Div> {
    let (back, front) = if main { LIT } else { (HIGHLIGHT, TEXT) };
    button
        .h(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(back))
        .focus_visible(|s| s.border_color(rgb(if main { PHYSICAL.0 } else { TEXT })))
        .hover(|s| s.opacity(0.85))
        .bg(rgb(back))
        .text_color(rgb(front))
        .text_size(px(11.))
}

impl Mixer {
    fn chosen_scene(&self) -> Option<&Arc<Scene>> {
        self.layout.scenes.iter().find(|s| s.chosen)
    }
    pub fn update_scenes(&mut self) {
        if self.scenes.looked.is_none_or(|l| l.elapsed() >= LOOK) {
            self.scenes.looked = Some(Instant::now());
            self.scenes.changed = self.chosen_scene().is_some() && self.session.is_scene_changed();
        }
        if let Some(open) = &self.scenes.open
            && !self.layout.scenes.iter().any(|s| s.id == *open)
        {
            (self.scenes.open, self.scenes.naming) = (None, None);
        }
    }
    /// After something was done with scenes
    pub fn look_at_scenes(&mut self, cx: &mut Context<Self>) {
        self.layout = self.session.layout();
        self.scenes.looked = None;
        self.update_scenes();
        cx.notify();
    }
    /// For the button
    pub fn scene_summary(&self) -> String {
        match self.chosen_scene() {
            Some(scene) if self.scenes.changed => format!("Scene: {}, changed", scene.name),
            Some(scene) => format!("Scene: {}", scene.name),
            None => "Scenes".into(),
        }
    }

    fn name_scene(&mut self, id: String, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| Field::new(name, "Name of the scene", window, cx));
        cx.subscribe_in(&field, window, move |this, field, ended, window, cx| {
            if let Ended::With(new) = ended
                && !new.is_empty()
            {
                let new = new.chars().take(64).collect();
                this.problem = this.session.set_scene(&id, |s| s.name = new).err();
            }
            if this.scenes.naming.as_ref() == Some(field) {
                let had_keyboard = field.read(cx).is_focused(window);
                this.scenes.naming = None;
                if let Some(menu) = this.menu.as_ref().filter(|_| had_keyboard) {
                    window.focus(&menu.focus.clone(), cx);
                }
            }
            this.look_at_scenes(cx);
        })
        .detach();
        self.scenes.naming = Some(field);
        cx.notify();
    }
    /// Keeps how it is now as the scene that was chosen last.
    pub fn save_chosen(&mut self, cx: &mut Context<Self>) {
        self.touch_key();
        if let Some(id) = self.chosen_scene().map(|s| s.id.clone()) {
            self.session.save_scene(&id);
        }
        self.look_at_scenes(cx);
    }
    pub fn add_scene(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let taken = |n: &String| self.layout.scenes.iter().any(|s| s.name == *n);
        let name = (1..).map(|n| format!("Scene {n}")).find(|n| !taken(n)).unwrap_or_default();
        match self.session.add_scene(&name) {
            Ok(id) => {
                self.scenes.open = Some(id.clone());
                self.name_scene(id, &name, window, cx);
            }
            Err(e) => self.problem = Some(e),
        }
        self.look_at_scenes(cx);
    }

    pub fn scenes_panel(&self, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let open = self.scenes.open.as_ref().and_then(|id| self.layout.scenes.iter().find(|s| s.id == *id));
        let parts = match open {
            Some(scene) => self.one_scene(&scene.clone(), cx),
            None => self.all_scenes(cx),
        };
        foot_panel("scenes-panel", "Scenes", focus, parts, self.room())
    }

    fn all_scenes(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let scenes = &self.layout.scenes;
        let row = |(at, scene): (usize, &Arc<Scene>), cx: &mut Context<Self>| {
            let (id, other) = (scene.id.clone(), scene.id.clone());
            let choose = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.problem = this.session.choose_scene(&id).err();
                this.look_at_scenes(cx);
            };
            let settings = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.scenes.open = Some(other.clone());
                // what was pressed is gone
                if let Some(menu) = &this.menu {
                    window.focus(&menu.focus.clone(), cx);
                }
                cx.notify();
            };
            let does = Does::Scene(scene.id.clone());
            let key = self.layout.controls.iter().filter(|c| c.does == does).find_map(|c| c.key.as_ref());
            let changed = scene.chosen && self.scenes.changed;
            let label = format!("{}{}", scene.name, if scene.chosen { ", chosen" } else { "" });
            let button = self
                .pressable(format!("scene-{at}"), Role::MenuItemRadio, label, choose, cx)
                .flex_1()
                .min_w_0()
                .h(px(28.))
                .pl(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .hover(|s| s.bg(rgb(HIGHLIGHT)))
                .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                .child(div().flex_none().w(px(20.)).children(scene.chosen.then(|| icon(9., TEXT, TICK))))
                .child(div().min_w_0().truncate().text_size(px(13.)).child(scene.name.clone()))
                .children(changed.then(|| small("changed", SOLOED.0).flex_none().ml(px(8.))))
                .child(div().flex_1())
                .children(key.map(|k| small(hotkeys::text(k), SECONDARY).flex_none().mr(px(10.))));
            let more = self
                .pressable(
                    format!("scene-more-{at}"),
                    Role::Button,
                    format!("Settings of {}", scene.name),
                    settings,
                    cx,
                )
                .flex_none()
                .size(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .hover(|s| s.bg(rgb(HIGHLIGHT)))
                .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                .child(icon(9., SECONDARY, ONWARD));
            div().flex_none().flex().child(button).child(more)
        };
        let rows: Vec<_> = scenes.iter().enumerate().map(|s| row(s, cx)).collect();
        let list = div().id("scene-rows").max_h(px(300.)).overflow_y_scroll().flex().flex_col().px(px(6.)).pb(px(6.));
        let title = div().pl(px(34.)).pt(px(12.)).pb(px(4.)).child(small("Scenes", SECONDARY));
        let save = self.chosen_scene().filter(|_| self.scenes.changed).map(|scene| {
            let press = |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| this.save_chosen(cx);
            let text = format!("Save changes to {}", scene.name);
            let button = self.pressable("scene-save".into(), Role::Button, text.clone(), press, cx);
            wide(button, true).px(px(8.)).child(div().min_w_0().truncate().child(text))
        });
        let new = "New scene from how it is now";
        let new = self.pressable("scene-new".into(), Role::Button, new.into(), Self::add_scene, cx).child(new);
        let about = match scenes.len() {
            0 => "A scene keeps how the mixer is set: levels, where strips go, and effects. One click sets it again.",
            _ => "A click on a scene sets the mixer as it was saved.",
        };
        let about = small(about, SECONDARY).line_height(px(14.));
        let below = part().gap(px(8.)).child(about).children(save).child(wide(new, false));
        let some = !scenes.is_empty();
        let mut parts = vec![];
        if some {
            parts.push(title.into_any_element());
            parts.push(list.children(rows).into_any_element());
            parts.push(line().into_any_element());
        }
        parts.push(below.into_any_element());
        parts
    }

    fn one_scene(&self, scene: &Scene, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let back = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.scenes.open = None;
            if let Some(menu) = &this.menu {
                window.focus(&menu.focus.clone(), cx);
            }
            cx.notify();
        };
        let back = self
            .pressable("scene-back".into(), Role::Button, "All scenes".into(), back, cx)
            .flex_none()
            .size(px(22.))
            .ml(px(-6.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .hover(|s| s.bg(rgb(HIGHLIGHT)))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .child(icon(10., SECONDARY, BACK));
        let name = match &self.scenes.naming {
            Some(field) => div().flex_1().min_w_0().child(field.clone()),
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(scene.name.clone()),
        };
        let top = div().h(px(44.)).px(px(15.)).flex().items_center().gap(px(4.)).child(back).child(name);
        type Part = fn(&mut Scene) -> &mut bool;
        let parts: [(&str, &str, bool, Part); 3] = [
            ("levels", "Levels, mute and solo", scene.levels, |s| &mut s.levels),
            ("routes", "Where strips go", scene.routes, |s| &mut s.routes),
            ("effects", "Effects and delays", scene.effects, |s| &mut s.effects),
        ];
        let switches = parts.map(|(id, text, on, part)| {
            let scene = scene.id.clone();
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.problem = this.session.set_scene(&scene, |s| *part(s) = !on).err();
                this.look_at_scenes(cx);
            };
            let switch = self.pressable(format!("scene-sets-{id}"), Role::Switch, text.into(), press, cx);
            let row = div().h(px(28.)).flex().items_center().justify_between().text_size(px(13.));
            row.child(text).child(drawn_switch(switch, on))
        });
        let about = "Strips, sources and devices stay as they are. A strip that was added later isn't touched.";
        let sets = div().px(px(15.)).pb(px(12.)).flex().flex_col().child(small("What it sets", SECONDARY));
        let sets = sets.children(switches).child(small(about, SECONDARY).mt(px(6.)).line_height(px(14.)));
        let fades: Vec<_> = FADES
            .iter()
            .map(|seconds| {
                let (id, seconds) = (scene.id.clone(), *seconds);
                let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    this.problem = this.session.set_scene(&id, |s| s.fade = seconds).err();
                    this.look_at_scenes(cx);
                };
                let text = if seconds == 0.0 { "Off".to_owned() } else { format!("{seconds} s") };
                self.one_of(format!("scene-fade-{seconds}"), text, scene.fade == seconds, press, cx)
            })
            .collect();
        let fades = div().flex().gap(px(4.)).children(fades);
        let fade = div().h(px(49.)).px(px(15.)).flex().items_center().justify_between();
        let fade = fade.child(small("Levels fade over", SECONDARY)).child(fades);
        let id = scene.id.clone();
        let save = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.session.save_scene(&id);
            this.look_at_scenes(cx);
        };
        let text = format!("Save how it is now as {}", scene.name);
        let save = self.pressable("scene-keep".into(), Role::Button, text.clone(), save, cx);
        let save = wide(save, false).px(px(8.)).child(div().min_w_0().truncate().child(text));
        let (id, old) = (scene.id.clone(), scene.name.clone());
        let rename = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.name_scene(id.clone(), &old, window, cx);
        };
        let rename = self.pressable("scene-rename".into(), Role::Button, "Rename".into(), rename, cx);
        let id = scene.id.clone();
        let remove = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.session.remove_scene(&id);
            this.sync_keys();
            if let Some(menu) = &this.menu {
                window.focus(&menu.focus.clone(), cx);
            }
            this.look_at_scenes(cx);
        };
        let remove = self.pressable("scene-remove".into(), Role::Button, "Remove".into(), remove, cx);
        let both = div().flex().gap(px(8.));
        let both = both.child(wide(rename, false).flex_1().child("Rename"));
        let both = both.child(wide(remove, false).flex_1().child("Remove"));
        vec![
            top.into_any_element(),
            sets.into_any_element(),
            line().into_any_element(),
            fade.into_any_element(),
            line().into_any_element(),
            part().gap(px(6.)).child(save).child(both).into_any_element(),
        ]
    }
}

//! Presets: effects to use on any strip. They belong to the computer, not to a setup. From the design (FigCraft,
//! "Scenes, controls, undo and presets").

use crate::effects::CROSS;
use crate::field::{Ended, Field};
use crate::look::*;
use crate::mixer::{List, Mixer};
use crate::options::link;
use crate::plugins::line;
use crate::remote::small;
use crate::scenes::wide;
use crate::strips::{DOWN, TICK, icon};
use busmix_io::{Compressor, Equalizer, Gate, NoiseRemoval, Preset, Strip, files};
use gpui::{AnyElement, Context, Entity, FocusHandle, IntoElement, Role, Window, deferred, div, prelude::*, px, rgb};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Next to the setup
const FILE: &str = "presets.toml";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    name: String,
    effects: Preset,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Kept {
    #[serde(rename = "preset")]
    presets: Vec<Named>,
}

#[derive(Default)]
pub struct Presets {
    own: Vec<Named>,
    file: Option<PathBuf>,
    /// Why they can't be read. Then nothing is written over them.
    unread: Option<String>,
    /// The name of the one that was chosen for a strip, by the strip's ID
    chosen: HashMap<String, String>,
    /// The one that's getting a name
    naming: Option<(usize, Entity<Field>)>,
    /// One that's removed with the next click
    going: Option<usize>,
}

/// Starting points, made from what's usual for them
fn ready_made() -> Vec<Named> {
    let gate = |threshold, range| Gate { on: true, threshold, range, hold: 200.0, release: 200.0 };
    let usual = Equalizer { on: true, cutting: true, ..Default::default() };
    let voice = Equalizer { cut: 80.0, low_mid: 300.0, low_mid_gain: -2.5, mid: 3500.0, mid_gain: 3.0, ..usual };
    let soft = Compressor { on: true, threshold: -22.0, ratio: 3.0, attack: 8.0, release: 150.0, makeup: 4.0 };
    let clear = Preset { equalizer: voice.clone(), compressor: soft.clone(), ..Default::default() };
    let noisy = Preset {
        noise: NoiseRemoval { on: true, amount: 40.0 },
        gate: Some(gate(-48.0, 20.0)),
        equalizer: Equalizer { cut: 100.0, ..voice },
        ..clear.clone()
    };
    let bass = Equalizer { cut: 35.0, low: 80.0, low_gain: 2.0, low_mid: 250.0, low_mid_gain: -3.0, ..usual.clone() };
    let bass = Equalizer { mid: 900.0, mid_gain: 2.0, ..bass };
    let even = Compressor { threshold: -24.0, ratio: 4.0, attack: 25.0, release: 180.0, ..soft.clone() };
    let guitar = Equalizer { cut: 80.0, low_mid: 220.0, low_mid_gain: -3.0, mid: 5000.0, mid_gain: 2.0, ..usual };
    let light = Compressor { threshold: -20.0, ratio: 2.5, attack: 20.0, release: 200.0, makeup: 2.0, ..soft };
    let strings = |equalizer, compressor| Preset { equalizer, compressor, ..Default::default() };
    let all = [
        ("Clear voice", clear),
        ("Voice in a noisy room", noisy),
        ("Bass guitar", strings(bass, even)),
        ("Acoustic guitar", strings(guitar, light)),
    ];
    // an input's gate is off in those without one
    let whole = |p: Preset| Preset { gate: p.gate.or(Some(Gate::default())), ..p };
    all.into_iter().map(|(name, effects)| Named { name: name.into(), effects: whole(effects) }).collect()
}

impl Presets {
    pub fn new(setup: Option<&Path>) -> Self {
        let file = setup.map(|s| s.with_file_name(FILE));
        let read = |f: &PathBuf| match std::fs::read_to_string(f) {
            Ok(text) => toml::from_str::<Kept>(&text).map_err(|e| format!("{}: {e}", f.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Kept::default()),
            Err(e) => Err(format!("{}: {e}", f.display())),
        };
        let (own, unread) = match file.as_ref().map(read) {
            Some(Ok(kept)) => (kept.presets, None),
            Some(Err(e)) => (vec![], Some(e)),
            None => (vec![], None),
        };
        Self { own, file, unread, ..Default::default() }
    }
    fn save(&self) -> Result<(), String> {
        if let Some(why) = &self.unread {
            return Err(why.clone());
        }
        let Some(file) = &self.file else { return Ok(()) };
        let text = toml::to_string(&Kept { presets: self.own.clone() }).map_err(|e| e.to_string())?;
        files::write(file, &text)
    }
    fn find(&self, name: &str) -> Option<Named> {
        self.own.iter().cloned().chain(ready_made()).find(|p| p.name == name)
    }
    fn is_taken(&self, name: &str) -> bool {
        self.find(name).is_some()
    }
}

#[cfg(feature = "pictures")]
impl Presets {
    /// Two that somebody made, one of them from a strip and chosen for it
    pub fn pretend(&mut self, strip: Strip, id: &str, controls: &busmix_io::engine::Controls) {
        let effects = Preset::of(strip, controls);
        self.own =
            ["My voice", "Guest in the studio"].map(|n| Named { name: n.into(), effects: effects.clone() }).into();
        self.chosen.insert(id.into(), "My voice".into());
    }
}

impl Mixer {
    fn strip_id(&self, strip: Strip) -> Option<String> {
        match strip {
            Strip::Input(i) => self.layout.input(i).map(|i| i.id.clone()),
            Strip::Bus(b) => self.layout.bus(b).map(|b| b.id.clone()),
        }
    }
    /// The preset a strip has, and whether it was changed since. One that was chosen before the mixer started is found
    /// by what it does.
    fn preset_of(&self, strip: Strip) -> Option<(String, bool)> {
        let controls = self.controls();
        let chosen = self.strip_id(strip).and_then(|id| self.presets.chosen.get(&id));
        if let Some(chosen) = chosen.and_then(|name| self.presets.find(name)) {
            return Some((chosen.name, !chosen.effects.is_on(strip, controls)));
        }
        let own = self.presets.own.iter().find(|p| p.effects.is_on(strip, controls)).cloned();
        let same = own.or_else(|| ready_made().into_iter().find(|p| p.effects.is_on(strip, controls)));
        same.map(|p| (p.name, false))
    }
    fn save_presets(&mut self, cx: &mut Context<Self>) {
        self.problem = self.presets.save().err();
        cx.notify();
    }

    fn name_preset(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.presets.own[at].name.clone();
        let field = cx.new(|cx| Field::new(&old, "Name of the preset", window, cx));
        cx.subscribe_in(&field, window, move |this, field, ended, window, cx| {
            if this.presets.naming.as_ref().is_none_or(|(_, now)| now != field) {
                return;
            }
            let had_keyboard = field.read(cx).is_focused(window);
            this.presets.naming = None;
            if let Ended::With(new) = ended {
                let new: String = new.chars().take(64).collect();
                // names are how they're known
                if !new.is_empty() && !this.presets.is_taken(&new) {
                    this.presets.chosen.values_mut().filter(|c| **c == old).for_each(|c| *c = new.clone());
                    this.presets.own[at].name = new;
                }
            }
            if let Some(menu) = this.options.as_ref().filter(|_| had_keyboard) {
                window.focus(&menu.focus.clone(), cx);
            }
            this.save_presets(cx);
        })
        .detach();
        self.presets.naming = Some((at, field));
        cx.notify();
    }

    /// Takes what's being typed.
    pub fn finish_naming(&self, cx: &mut Context<Self>) {
        let preset = self.presets.naming.as_ref().map(|(_, field)| field);
        for field in preset.into_iter().chain(&self.scenes.naming) {
            field.update(cx, |field, cx| field.end(true, cx));
        }
    }

    /// The button beside Reset
    pub fn presets_button(&self, strip: Strip, cx: &mut Context<Self>) -> AnyElement {
        let text = match self.preset_of(strip) {
            Some((name, true)) => format!("Preset: {name}, changed"),
            Some((name, false)) => format!("Preset: {name}"),
            None => "Presets".into(),
        };
        let open = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.presets.going = None;
            this.open_menu(List::Presets(strip), window, cx);
        };
        let button = self.pressable("presets".into(), Role::Button, text.clone(), open, cx);
        let button = link(button).flex().items_center().gap(px(6.)).text_color(rgb(TEXT));
        button.child(div().max_w(px(260.)).truncate().child(text)).child(icon(9., SECONDARY, DOWN)).into_any_element()
    }

    pub fn presets_panel(&self, strip: Strip, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let now = self.preset_of(strip);
        let row = |id: String, preset: &Named, own: Option<usize>, cx: &mut Context<Self>| {
            if let Some((_, field)) = self.presets.naming.as_ref().filter(|(at, _)| Some(*at) == own) {
                return div().flex_none().h(px(26.)).pl(px(24.)).pr(px(6.)).child(field.clone()).into_any_element();
            }
            let chosen = now.as_ref().is_some_and(|(name, _)| *name == preset.name);
            let going = own.is_some() && self.presets.going == own;
            let wanted = preset.clone();
            let choose = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.presets.going = None;
                this.problem = this.session.set_effects(strip, &wanted.name, &wanted.effects).err();
                if let Some(id) = this.strip_id(strip) {
                    this.presets.chosen.insert(id, wanted.name.clone());
                }
                cx.notify();
            };
            let text = if going { format!("Click × again to remove {}", preset.name) } else { preset.name.clone() };
            let button = self
                .pressable(id.clone(), Role::MenuItemRadio, text.clone(), choose, cx)
                .flex_1()
                .min_w_0()
                .h(px(26.))
                .pl(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .hover(|s| s.bg(rgb(HIGHLIGHT)))
                .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                .text_size(px(13.))
                .child(div().flex_none().w(px(20.)).children(chosen.then(|| icon(9., TEXT, TICK))))
                .child(div().min_w_0().truncate().when(going, |d| d.text_color(rgb(SOLOED.0))).child(text));
            let remove = own.map(|at| {
                // it can't be undone, as it isn't part of a setup
                let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    if this.presets.going.take() != Some(at) {
                        this.presets.going = Some(at);
                        cx.notify();
                        return;
                    }
                    this.presets.own.remove(at);
                    if let Some(menu) = &this.options {
                        window.focus(&menu.focus.clone(), cx);
                    }
                    this.save_presets(cx);
                };
                self.pressable(format!("{id}-remove"), Role::Button, format!("Remove {}", preset.name), press, cx)
                    .flex_none()
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .hover(|s| s.bg(rgb(HIGHLIGHT)))
                    .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                    .child(icon(8., SECONDARY, CROSS))
            });
            div().flex_none().flex().child(button).children(remove).into_any_element()
        };
        let title =
            |text: &'static str| div().flex_none().h(px(24.)).pl(px(28.)).pt(px(6.)).child(small(text, SECONDARY));
        let mut rows = vec![];
        if !self.presets.own.is_empty() {
            rows.push(title("My presets").into_any_element());
            for (at, preset) in self.presets.own.iter().enumerate() {
                rows.push(row(format!("preset-{at}"), preset, Some(at), cx));
            }
            rows.push(line().my(px(4.)).into_any_element());
        }
        rows.push(title("Ready-made").into_any_element());
        for (at, preset) in ready_made().iter().enumerate() {
            rows.push(row(format!("preset-ready-{at}"), preset, None, cx));
        }
        let changed = now.as_ref().filter(|(_, changed)| *changed);
        let save = changed.and_then(|(name, _)| self.presets.own.iter().position(|p| p.name == *name)).map(|at| {
            let text = format!("Save changes to {}", self.presets.own[at].name);
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.presets.own[at].effects = Preset::of(strip, this.controls());
                this.save_presets(cx);
            };
            let button = self.pressable("preset-save".into(), Role::Button, text.clone(), press, cx);
            wide(button, true).px(px(8.)).child(div().min_w_0().truncate().child(text))
        });
        let new = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            let name = (1..).map(|n| format!("Preset {n}")).find(|n| !this.presets.is_taken(n)).unwrap_or_default();
            let effects = Preset::of(strip, this.controls());
            this.presets.own.push(Named { name: name.clone(), effects });
            if let Some(id) = this.strip_id(strip) {
                this.presets.chosen.insert(id, name);
            }
            this.presets.going = None;
            this.save_presets(cx);
            this.name_preset(this.presets.own.len() - 1, window, cx);
        };
        let text = "New preset from these effects";
        let new = self.pressable("preset-new".into(), Role::Button, text.into(), new, cx).child(text);
        let below = div().flex_none().p(px(13.)).flex().flex_col().gap(px(6.)).children(save).child(wide(new, false));
        let [_, room] = self.options_room();
        let panel = div()
            .id("presets-panel")
            .role(Role::Menu)
            .aria_label("Presets")
            .track_focus(focus)
            .tab_stop(true)
            .occlude()
            .w(px(300.))
            .max_h(px(room + 18.0))
            .flex()
            .flex_col()
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .shadow_lg()
            .bg(rgb(POPUP))
            .child(
                div()
                    .id("preset-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(5.))
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .child(line())
            .child(below);
        deferred(panel).with_priority(2).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use busmix_io::engine::Controls;

    #[test]
    fn what_is_ready_made_fits_the_effects() {
        let all = ready_made();
        assert_eq!(all.len(), 4);
        for preset in all {
            let text = toml::to_string(&preset).unwrap();
            assert_eq!(toml::from_str::<Named>(&text).unwrap(), preset);
            // a value beyond what the effect can do would come back as another one
            let session = busmix_io::Session::start(
                &busmix_io::Config::parse("input = [{ id = 'i', name = 'I' }]").unwrap(),
                None,
            );
            let session = session.unwrap();
            session.set_effects(Strip::Input(0), &preset.name, &preset.effects).unwrap();
            let controls: &Controls = session.controls();
            assert!(preset.effects.is_on(Strip::Input(0), controls), "{}", preset.name);
        }
    }
}

//! The applications that record a bus instead of their microphone, from the design (FigCraft, "Applications that record a
//! bus").

use crate::choices::{Act, Row, item};
use crate::look::*;
use crate::mixer::{List, Mixer};
use busmix_io::{App, Device, Layout, Listener, platform};
use gpui::{AnyElement, Context, Role, Window, div, prelude::*, px, rgb};

/// Whether applications can be given a microphone on this system
pub const HEARS: bool = platform::HEARS || cfg!(any(test, feature = "pictures"));

/// Whether all others get their microphone through the mixer meanwhile
pub const PASSES: bool = platform::PASSES;

const ELSEWHERE: &str = "uses another microphone";

/// What an application that was given a bus does
#[derive(Clone, Copy, PartialEq)]
enum State {
    /// It doesn't record
    Quiet,
    Records,
    /// It has a microphone of its own choice
    Elsewhere,
}

fn state(listeners: &[Listener], app: &str, bus: &str) -> State {
    match listeners.iter().find(|l| l.app.eq_ignore_ascii_case(app)) {
        Some(l) if l.hears.iter().any(|b| b == bus) => State::Records,
        Some(_) => State::Elsewhere,
        None => State::Quiet,
    }
}

/// The applications that could record a bus. `name` is what people call one that isn't found.
pub fn rows(
    layout: &Layout,
    bus: usize,
    apps: &[App],
    listeners: &[Listener],
    name: impl Fn(&str) -> String,
) -> Vec<Row> {
    let Some(bus) = layout.bus(bus) else { return vec![] };
    let is = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let mut rows = vec![Row::Title("Applications that record this")];
    for app in apps {
        let chosen = bus.heard_by.iter().find(|a| is(a, &app.id));
        if chosen.is_none() && !app.regular {
            continue;
        }
        let other = layout.buses.iter().find(|b| b.index != bus.index && b.heard_by.iter().any(|a| is(a, &app.id)));
        let detail = match (chosen, other) {
            (Some(_), _) => match state(listeners, &app.id, &bus.id) {
                State::Quiet => String::new(),
                State::Records => "Recording".into(),
                State::Elsewhere => "Uses another microphone".into(),
            },
            (None, Some(other)) => format!("Hears {}", other.name),
            (None, None) => String::new(),
        };
        // removed as it was saved
        let id = chosen.unwrap_or(&app.id).clone();
        rows.push(item(&app.name, detail, chosen.is_some(), Act::Hears(id, chosen.is_none())));
    }
    for gone in bus.heard_by.iter().filter(|a| !apps.iter().any(|app| is(a, &app.id))) {
        rows.push(item(name(gone), "Not running", true, Act::Hears(gone.clone(), false)));
    }
    rows.push(Row::Line);
    let note = "They need \"Default\" as the microphone in their own settings. Some only follow after a restart.";
    rows.push(Row::Note(note.into()));
    rows
}

/// What applications can record that have no bus. `usual` is the name of the default input.
pub fn microphones(chosen: Option<&str>, devices: &[Device], usual: impl Fn() -> Option<String>) -> Vec<Row> {
    let act = |id: Option<&str>| Act::OtherMicrophone(id.map(Into::into));
    let mut rows = vec![Row::Back("Microphone for all other applications".into(), Act::Settings), Row::Break];
    rows.push(item("Default input", usual().unwrap_or_default(), chosen.is_none(), act(None)));
    let real = devices.iter().filter(|d| !d.own && d.inputs > 0);
    rows.extend(real.map(|d| item(&d.name, "", chosen == Some(&d.id), act(Some(&d.id)))));
    if let Some(gone) = chosen.filter(|c| !devices.iter().any(|d| d.id == *c)) {
        rows.push(item(gone, "Not connected", true, act(Some(gone))));
    }
    rows
}

impl Mixer {
    /// The name of that microphone now. A chosen one that isn't connected is the default input meanwhile.
    pub fn find_other_microphone(&self) -> String {
        if !PASSES {
            return String::new();
        }
        let named = |id: &String| platform::devices().ok()?.into_iter().find(|d| d.id == *id).map(|d| d.name);
        let chosen = self.layout.microphone.as_ref().and_then(named);
        chosen.or_else(platform::usual_microphone).unwrap_or_else(|| "None".into())
    }

    pub fn update_hearing(&mut self) {
        self.listeners = self.session.listeners();
        #[cfg(any(test, feature = "pictures"))]
        if let Some(pretend) = &self.pretend_listeners {
            self.listeners = pretend.clone();
        }
        for app in self.layout.buses.iter().flat_map(|b| &b.heard_by) {
            // asking the system takes too long for each frame
            if !self.app_names.contains_key(app) {
                self.app_names.insert(app.clone(), platform::app_name(app));
            }
        }
    }
    pub fn app_name(&self, app: &str) -> String {
        self.app_names.get(app).cloned().unwrap_or_else(|| platform::app_name(app))
    }

    /// Those of a bus, for the bottom of its strip
    pub fn hearing(&self, bus: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(bus) = self.layout.bus(bus).filter(|_| HEARS) else { return vec![] };
        let list = List::Listeners(bus.index);
        let row = |app: &String, cx: &mut Context<Self>| {
            let (name, state) = (self.app_name(app), state(&self.listeners, app, &bus.id));
            let says = match state {
                State::Quiet => String::new(),
                State::Records => ", recording".into(),
                State::Elsewhere => format!(", {ELSEWHERE}"),
            };
            let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.open_menu(list, window, cx);
            };
            let id = format!("hears-{}-{app}", bus.index);
            let colour = if state == State::Elsewhere { PROBLEM } else { TEXT };
            let line = div()
                .h(px(20.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().truncate().text_color(rgb(colour)).child(name.clone()))
                .children((state == State::Records).then(|| div().text_color(rgb(VIRTUAL.0)).child("Recording")));
            self.pressable(id, Role::Button, format!("{} is recorded by {name}{says}", bus.name), press, cx)
                .flex_none()
                .rounded(px(3.))
                .hover(|s| s.bg(rgb(BUTTON)))
                .focus_visible(|s| s.bg(rgb(BUTTON)))
                .child(line)
                .children(
                    (state == State::Elsewhere)
                        .then(|| div().pb(px(4.)).text_size(px(10.)).text_color(rgb(SECONDARY)).child(ELSEWHERE)),
                )
                .into_any_element()
        };
        bus.heard_by.iter().map(|app| row(app, cx)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use busmix_io::{Bus, Config, Session};

    #[test]
    fn applications_say_what_they_hear() {
        let bus = |id: &str, heard: &[&str]| Bus {
            heard_by: heard.iter().map(|a| (*a).into()).collect(),
            ..Bus::new(id.into(), id.to_uppercase())
        };
        let buses = vec![bus("call", &["Chat.exe", "gone", "zoom"]), bus("film", &["browser"])];
        let layout = Session::start(&Config { buses, ..Default::default() }, None).unwrap().layout();
        let app = |id: &str, regular| App { id: id.into(), name: format!("The {id}"), playing: false, regular };
        let apps = [app("chat.exe", true), app("zoom", false), app("browser", true), app("new", true), app("x", false)];
        let listener = |app: &str, hears: &str| Listener { app: app.into(), hears: vec![hears.into()], others: false };
        let listeners = [listener("chat.exe", "call"), listener("zoom", "film")];
        let found = rows(&layout, 0, &apps, &listeners, |a| a.to_uppercase());
        let found: Vec<_> = found
            .iter()
            .filter_map(|r| match r {
                Row::Item { text, detail, chosen, act } => Some((text.as_str(), detail.as_str(), *chosen, act.clone())),
                _ => None,
            })
            .collect();
        let hears = |app: &str, on| Act::Hears(app.into(), on);
        assert_eq!(
            found,
            [
                ("The chat.exe", "Recording", true, hears("Chat.exe", false)),
                ("The zoom", "Uses another microphone", true, hears("zoom", false)),
                ("The browser", "Hears FILM", false, hears("browser", true)),
                ("The new", "", false, hears("new", true)),
                ("GONE", "Not running", true, hears("gone", false)),
            ]
        );
    }

    #[test]
    fn a_microphone_for_all_others_can_be_chosen() {
        let device = |id: &str, inputs, own| Device {
            id: id.into(),
            name: format!("The {id}"),
            inputs,
            outputs: 0,
            stereo_inputs: [0, 1],
            stereo_outputs: [0, 1],
            rate: 48_000,
            default_input: false,
            default_output: false,
            own,
            built_in: false,
            problem: None,
        };
        let devices = [device("desk", 1, false), device("speakers", 0, false), device("busmix:b1", 2, true)];
        let found = |chosen: Option<&str>| {
            let rows = microphones(chosen, &devices, || Some("Built-in".into()));
            let item = |r: Row| match r {
                Row::Item { text, detail, chosen, .. } => Some((text, detail, chosen)),
                _ => None,
            };
            rows.into_iter().filter_map(item).collect::<Vec<_>>()
        };
        let row = |text: &str, detail: &str, chosen| (text.to_owned(), detail.to_owned(), chosen);
        assert_eq!(found(None), [row("Default input", "Built-in", true), row("The desk", "", false)]);
        let gone =
            [row("Default input", "Built-in", false), row("The desk", "", false), row("old", "Not connected", true)];
        assert_eq!(found(Some("old")), gone);
    }
}

//! The panels with a strip's plugins and with those to choose from, from the design (FigCraft, "Plugins").

use crate::effects::{CROSS, bar, drawn_switch};
use crate::field::Field;
use crate::look::*;
use crate::mixer::{Fader, Held, List, Mixer};
use crate::strips::icon;
use busmix_io::{Condition, Found, FoundPlugin, Plugin, PluginPlace};
use gpui::{
    AnyElement, AppContext, Bounds, Context, Div, Entity, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    PathBuilder, Role, ScrollStrategy, SharedString, Stateful, UniformListScrollHandle, Window, anchored, canvas,
    deferred, div, point, prelude::*, px, rgb, uniform_list,
};

const WIDTH: f32 = 360.0;
/// A plugin in the list of a strip
const ROW: f32 = 46.0;
/// One to choose
const CHOICE: f32 = 40.0;
/// Something about a plugin that needs a look
const WARNING: (u32, u32) = SOLOED;

/// What's open while a plugin is chosen.
pub struct Picker {
    field: Entity<Field>,
    /// The one that Enter adds
    marked: usize,
    /// What was searched for then
    text: String,
    scroll: UniformListScrollHandle,
}

impl Picker {
    pub fn new(window: &mut Window, cx: &mut Context<Mixer>) -> Self {
        let field = cx.new(|cx| Field::search("Search by name or maker", window, cx));
        cx.observe(&field, |this: &mut Mixer, field, cx| {
            let text = field.read(cx).text().to_owned();
            if let Some(picker) = this.picker.as_mut().filter(|p| p.text != text) {
                (picker.text, picker.marked) = (text, 0);
                picker.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
            cx.notify();
        })
        .detach();
        Self { field, marked: 0, text: String::new(), scroll: UniformListScrollHandle::new() }
    }
}

/// A line of the list to choose from.
#[derive(Clone, Debug, PartialEq)]
enum Choice {
    Plugin(FoundPlugin),
    Title,
    Unusable { name: String, problem: String, kind: &'static str },
}

/// What has all words of a search in its name or maker, those that can be used first.
fn matching(found: &Found, search: &str) -> Vec<Choice> {
    let search = search.to_lowercase();
    let fits = |text: String| {
        let text = text.to_lowercase();
        search.split_whitespace().all(|word| text.contains(word))
    };
    let usable = found.plugins.iter().filter(|p| fits(format!("{} {}", p.name, p.maker)));
    let mut all: Vec<Choice> = usable.cloned().map(Choice::Plugin).collect();
    let unusable = found.unusable.iter().filter(|u| fits(u.name.clone()));
    let mut unusable = unusable
        .map(|u| Choice::Unusable { name: u.name.clone(), problem: u.problem.clone(), kind: u.kind.name() })
        .peekable();
    if unusable.peek().is_some() {
        all.push(Choice::Title);
    }
    all.extend(unusable);
    all
}

fn count(many: usize) -> String {
    if many == 1 { "1 plugin".into() } else { format!("{many} plugins") }
}

/// What's wrong with a plugin, for people.
fn trouble(condition: &Condition) -> Option<String> {
    match condition {
        Condition::Starting | Condition::Works => None,
        Condition::Again => Some("Stopped working. Starting it again...".into()),
        Condition::GaveUp => Some("Off: it stopped working 3 times".into()),
        Condition::Missing => Some("Not on this computer. Settings are kept.".into()),
        Condition::Failed(problem) => {
            let mut rest = problem.chars();
            let first = rest.next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
            Some(first + rest.as_str())
        }
    }
}

pub fn milliseconds(ms: f64) -> String {
    if ms < 9.95 { format!("{ms:.1}") } else { format!("{ms:.0}") }
}

/// Six dots, to take a row by.
fn dots() -> impl IntoElement {
    let dot = |i: usize| bar((i / 2) as f32 * 4., (i % 2) as f32 * 4., 2., 2., OFF);
    div().relative().w(px(6.)).h(px(10.)).children((0..6).map(dot))
}

fn magnifier() -> impl IntoElement {
    let draw = |bounds: Bounds<gpui::Pixels>, (), window: &mut Window, _: &mut gpui::App| {
        let mut path = PathBuilder::stroke(px(1.5));
        let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
        for i in 0..=24 {
            let angle = i as f32 / 24.0 * std::f32::consts::TAU;
            let to = at(5.0 + 4.0 * angle.cos(), 5.0 + 4.0 * angle.sin());
            if i == 0 { path.move_to(to) } else { path.line_to(to) }
        }
        path.move_to(at(8.0, 8.0));
        path.line_to(at(11.5, 11.5));
        if let Ok(path) = path.build() {
            window.paint_path(path, rgb(SECONDARY));
        }
    };
    canvas(|_, _, _| (), draw).size(px(12.)).flex_none()
}

pub fn small(button: Stateful<Div>, text: &'static str) -> Stateful<Div> {
    button
        .flex_none()
        .h(px(22.))
        .px(px(11.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(HIGHLIGHT))
        .focus_visible(|s| s.border_color(rgb(TEXT)))
        .hover(|s| s.opacity(0.85))
        .bg(rgb(HIGHLIGHT))
        .text_size(px(11.))
        .child(text)
}

pub fn line() -> Div {
    div().flex_none().h(px(1.)).mx(px(5.)).bg(rgb(POPUP_BORDER))
}

/// Two lines: a name and what there is to say about it.
fn names(name: String, below: String, colours: [u32; 2]) -> Div {
    let below = div().truncate().text_size(px(11.)).text_color(rgb(colours[1])).child(below);
    div().flex_1().min_w_0().child(div().truncate().text_color(rgb(colours[0])).child(name)).child(below)
}

impl Mixer {
    fn plugins_of(&self, fader: Fader) -> &[PluginPlace] {
        fader.strip().map_or(&[], |s| self.layout.plugins(s))
    }
    fn condition(&self, key: u64) -> Condition {
        self.plugins.plugins.get(&key).cloned().unwrap_or_default()
    }

    /// The button on a strip: whether it has any, and how they are.
    pub fn plugin_button(&self, fader: Fader, name: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let all = self.plugins_of(fader);
        let wrong = all.iter().any(|p| self.condition(p.key).is_problem());
        // they rest on a strip with more channels, and the panel says so
        let rests = self.is_wide(fader);
        let colours = match () {
            _ if rests => (BUTTON, OFF),
            _ if wrong => WARNING,
            _ if all.iter().any(|p| p.on) => LIT,
            _ => (BUTTON, SECONDARY),
        };
        let many = if all.is_empty() { "Plugins".into() } else { count(all.len()) };
        let more = match () {
            _ if rests => ", only with 2 channels",
            _ if wrong => ", one needs a look",
            _ => "",
        };
        let label = format!("{name}: {many}{more}");
        let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(List::Plugins(fader), window, cx)
        };
        self.panel_button(format!("plugins-{}", fader.key()), "Plugins", label, colours, press, cx)
    }

    fn is_wide(&self, fader: Fader) -> bool {
        fader.strip().is_some_and(|s| self.layout.channels(s) > 2)
    }

    /// The frame both panels have.
    fn plugin_frame(
        &self,
        title: String,
        focus: &FocusHandle,
        close: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        content: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cross = self
            .pressable("plugins-close".into(), Role::Button, "Close".into(), close, cx)
            .p(px(3.))
            .rounded(px(3.))
            .hover(|s| s.bg(rgb(HIGHLIGHT)))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .child(icon(9., SECONDARY, CROSS));
        let head = div()
            .flex_none()
            .h(px(40.))
            .px(px(15.))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(div().flex_1().min_w_0().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(title.clone()))
            .child(cross);
        let panel = div()
            .id("plugins")
            .role(Role::Dialog)
            .aria_label(title)
            .track_focus(focus)
            .tab_stop(true)
            .occlude()
            .w(px(WIDTH))
            .flex()
            .flex_col()
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .shadow_lg()
            .bg(rgb(POPUP))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .child(head)
            .children(content);
        deferred(anchored().snap_to_window_with_margin(px(8.)).child(panel)).with_priority(2).into_any_element()
    }

    pub fn plugin_panel(&self, fader: Fader, name: &str, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let all = self.plugins_of(fader);
        let mut content: Vec<AnyElement> = vec![];
        if self.is_wide(fader) {
            let rest = match all.len() {
                0 => String::new(),
                1 => " Its plugin rests until then.".into(),
                n => format!(" Its {n} plugins rest until then."),
            };
            let text = format!("Plugins work on strips with 2 channels, and this one has more.{rest}");
            let text = div().px(px(15.)).pb(px(14.)).text_size(px(11.)).line_height(px(13.)).child(text);
            content.push(text.text_color(rgb(SECONDARY)).into_any_element());
            return self.plugin_frame(format!("Plugins of {name}"), focus, Self::close_menu, content, cx);
        }
        if all.is_empty() {
            let after = if matches!(fader, Fader::Input(_)) { "after Gate, EQ and Comp, and " } else { "" };
            let text = format!("No plugins yet. They work on the sound {after}before the fader.");
            let text =
                div().px(px(15.)).pb(px(14.)).max_w(px(270.)).text_size(px(11.)).line_height(px(13.)).child(text);
            content.push(text.text_color(rgb(SECONDARY)).into_any_element());
        } else {
            let rows = div().id("plugin-rows").px(px(5.)).pb(px(5.)).max_h(px(ROW * 8.0)).overflow_y_scroll();
            content
                .push(rows.children(all.iter().enumerate().map(|(at, p)| self.plugin(at, p, cx))).into_any_element());
        }
        content.push(line().into_any_element());
        let open = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(List::Picker(fader), window, cx)
        };
        let add = self
            .pressable("add-plugin".into(), Role::Button, "Add plugin".into(), open, cx)
            .px(px(4.))
            .rounded(px(3.))
            .hover(|s| s.bg(rgb(HIGHLIGHT)))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .child("+ Add plugin");
        let delay = fader.strip().and_then(|s| self.plugins.delays_ms.get(&s));
        let without = all.iter().any(|p| p.on && self.condition(p.key).is_problem());
        let note = match delay {
            _ if without => format!("{name} plays without {}", if all.len() == 1 { "it" } else { "them" }),
            Some(ms) => format!("Adds {} ms of delay", milliseconds(*ms)),
            None => String::new(),
        };
        let note = div().min_w_0().truncate().text_size(px(11.)).text_color(rgb(SECONDARY)).child(note);
        let foot = div().flex_none().h(px(41.)).pl(px(11.)).pr(px(15.)).flex().items_center().justify_between();
        content.push(foot.gap(px(12.)).child(add.flex_none()).child(note).into_any_element());
        self.plugin_frame(format!("Plugins of {name}"), focus, Self::close_menu, content, cx)
    }

    fn plugin(&self, at: usize, plugin: &PluginPlace, cx: &mut Context<Self>) -> AnyElement {
        let (key, name) = (plugin.key, plugin.name.clone());
        let condition = self.condition(key);
        let (gave_up, missing) = (condition == Condition::GaveUp, condition == Condition::Missing);
        let again = gave_up || matches!(condition, Condition::Failed(_));
        let on = plugin.on && !gave_up;
        let trouble = trouble(&condition);
        let colours =
            [if on && !missing { TEXT } else { SECONDARY }, if trouble.is_some() { WARNING.0 } else { SECONDARY }];
        let made = if plugin.maker.is_empty() { String::new() } else { format!(", {}", plugin.maker) };
        let below = trouble.unwrap_or_else(|| format!("{}{made}", plugin.kind.name()));

        let id = format!("plugin-move-{key}");
        let selector = id.clone();
        let handle = div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .role(Role::Button)
            .aria_label(format!("Move {name} with the up and down keys"))
            .focusable()
            .tab_stop(true)
            .flex_none()
            .w(px(18.))
            .h(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(3.))
            .cursor_grab()
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.hold(Held::Plugin(key), e.position, [0.0, -(at as f32)], [f32::INFINITY, ROW]);
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                match e.keystroke.key.as_str() {
                    "up" => this.session.move_plugin(key, at.saturating_sub(1)),
                    "down" => this.session.move_plugin(key, at + 1),
                    _ => return,
                }
                cx.notify();
                cx.stop_propagation();
            }))
            .child(dots());
        let turn = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.session.set_plugin_on(key, !on);
            if again {
                this.session.retry_plugin(key);
            }
            cx.notify();
        };
        let switch = if missing {
            div().w(px(28.)).flex_none().into_any_element()
        } else {
            let switch = self.pressable(format!("plugin-on-{key}"), Role::Switch, name.clone(), turn, cx);
            drawn_switch(switch, on).into_any_element()
        };
        let retry = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.session.retry_plugin(key);
            cx.notify();
        };
        let open = move |this: &mut Self, _: &mut Window, _: &mut Context<Self>| this.session.open_plugin(key);
        let button = if again {
            let label = format!("Try {name} again");
            Some(small(self.pressable(format!("plugin-retry-{key}"), Role::Button, label, retry, cx), "Try again"))
        } else if condition == Condition::Works && !self.plugins.windowless.contains(&key) {
            let label = format!("Open {name}");
            Some(small(self.pressable(format!("plugin-open-{key}"), Role::Button, label, open, cx), "Open"))
        } else {
            None
        };
        let remove = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.session.remove_plugin(key);
            cx.notify();
        };
        let remove = self
            .pressable(format!("plugin-remove-{key}"), Role::Button, format!("Remove {name}"), remove, cx)
            .flex_none()
            .p(px(3.))
            .rounded(px(3.))
            .hover(|s| s.bg(rgb(POPUP_BORDER)))
            .focus_visible(|s| s.bg(rgb(POPUP_BORDER)))
            .child(icon(9., SECONDARY, CROSS));
        let held = self.drag.as_ref().is_some_and(|d| d.held() == Held::Plugin(key));
        div()
            .id(SharedString::from(format!("plugin-{key}")))
            .flex_none()
            .h(px(ROW))
            .pl(px(4.))
            .pr(px(7.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(5.))
            .when(held, |d| d.bg(rgb(HIGHLIGHT)))
            .hover(|s| s.bg(rgb(HIGHLIGHT)))
            .child(handle)
            .child(switch)
            .child(names(name, below, colours))
            .children(button)
            .child(remove)
            .into_any_element()
    }

    fn choices(&self) -> Vec<Choice> {
        let search = self.picker.as_ref().map_or("", |p| &p.text);
        matching(&self.session.found_plugins(), search)
    }

    /// Adds a plugin and goes back to the strip's list.
    pub fn pick(&mut self, plugin: &FoundPlugin, window: &mut Window, cx: &mut Context<Self>) {
        let Some(List::Picker(fader)) = self.menu.as_ref().map(|m| m.list) else { return };
        let Some(strip) = fader.strip() else { return };
        let added = self.session.add_plugin(strip, &Plugin::new(plugin));
        self.open_menu(List::Plugins(fader), window, cx);
        self.problem = added.err();
    }
    fn leave_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(List::Picker(fader)) = self.menu.as_ref().map(|m| m.list) {
            self.open_menu(List::Plugins(fader), window, cx);
        }
    }

    /// Keys while a plugin is chosen. False if it's for others.
    pub fn pick_with(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.picker.is_none() {
            return false;
        }
        let searching = self.picker.as_ref().is_some_and(|p| p.field.read(cx).is_focused(window));
        let all = self.choices();
        let usable = all.iter().filter(|c| matches!(c, Choice::Plugin(_))).count();
        let Some(picker) = &mut self.picker else { return false };
        match key {
            "escape" => self.leave_picker(window, cx),
            // on a button, it's for that
            "enter" if searching => {
                if let Some(Choice::Plugin(plugin)) = all.get(picker.marked) {
                    self.pick(plugin, window, cx);
                }
            }
            "up" | "down" => {
                let to = if key == "up" { picker.marked.saturating_sub(1) } else { picker.marked + 1 };
                picker.marked = to.min(usable.saturating_sub(1));
                picker.scroll.scroll_to_item(picker.marked, ScrollStrategy::Nearest);
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    pub fn picker_panel(&self, fader: Fader, name: &str, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        debug_assert!(fader.strip().is_some());
        let Some(picker) = &self.picker else { return div().into_any_element() };
        let found = self.session.found_plugins();
        let choices = matching(&found, &picker.text);
        let field = div()
            .flex_none()
            .h(px(28.))
            .mx(px(11.))
            .px(px(9.))
            .flex()
            .items_center()
            .gap(px(4.))
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(PHYSICAL.0))
            .bg(rgb(TRACK))
            .child(magnifier())
            .child(div().flex_1().min_w_0().child(picker.field.clone()));
        let nothing = match (&found.looking, found.complete) {
            _ if !choices.is_empty() => None,
            (None, true) if found.plugins.is_empty() => Some("No plugins on this computer."),
            (None, true) => Some("No plugin has this in its name or maker."),
            _ => Some("Looking for plugins..."),
        };
        let list = match nothing {
            Some(text) => {
                let text = div().px(px(15.)).py(px(14.)).text_size(px(11.)).text_color(rgb(SECONDARY)).child(text);
                text.into_any_element()
            }
            None => {
                let height = (choices.len() as f32 * CHOICE).min(CHOICE * 9.5);
                let (many, marked) = (choices.len(), picker.marked);
                let rows = cx.processor(move |this: &mut Self, range: std::ops::Range<usize>, _, cx| {
                    let rows = range.filter_map(|i| Some((i, choices.get(i)?)));
                    rows.map(|(i, choice)| this.choice(choice, i == marked, cx)).collect()
                });
                let list = uniform_list("plugin-choices", many, rows).track_scroll(&picker.scroll).h(px(height));
                div().mt(px(8.)).mb(px(5.)).px(px(5.)).child(list).into_any_element()
            }
        };
        let state = match found.looking {
            Some((done, all)) if all > 0 => format!("Trying new ones: {} of {all}", done + 1),
            Some(_) => "Looking for plugins...".into(),
            None => format!("{} found", count(found.plugins.len())),
        };
        let again = |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.session.look_for_plugins(true);
            cx.notify();
        };
        let again = self.pressable("look-again".into(), Role::Button, "Look again".into(), again, cx);
        let foot = div()
            .flex_none()
            .h(px(40.))
            .px(px(15.))
            .flex()
            .items_center()
            .justify_between()
            .child(div().text_size(px(11.)).text_color(rgb(SECONDARY)).child(state))
            .child(small(again, "Look again").when(found.looking.is_some(), |d| d.opacity(0.4)));
        let content = vec![field.into_any_element(), list, line().into_any_element(), foot.into_any_element()];
        self.plugin_frame(format!("Add a plugin to {name}"), focus, Self::leave_picker, content, cx)
    }

    fn choice(&self, choice: &Choice, marked: bool, cx: &mut Context<Self>) -> AnyElement {
        let row = |names: Div, kind: &'static str, colour: u32| {
            let kind = div().flex_none().text_size(px(11.)).text_color(rgb(colour)).child(kind);
            div().size_full().px(px(10.)).flex().items_center().gap(px(10.)).child(names).child(kind)
        };
        let content = match choice {
            Choice::Title => {
                let title = div().size_full().px(px(10.)).pb(px(6.)).flex().items_end().text_size(px(11.));
                let title = title.border_t_1().border_color(rgb(POPUP_BORDER)).text_color(rgb(SECONDARY));
                return div().w_full().h(px(CHOICE)).child(title.child("Can't be used")).into_any_element();
            }
            Choice::Unusable { name, problem, kind } => {
                let row = row(names(name.clone(), problem.clone(), [OFF, OFF]), kind, OFF);
                return div().w_full().h(px(CHOICE)).child(row).into_any_element();
            }
            Choice::Plugin(p) => {
                row(names(p.name.clone(), p.maker.clone(), [TEXT, SECONDARY]), p.kind.name(), SECONDARY)
            }
        };
        let Choice::Plugin(plugin) = choice.clone() else { return content.into_any_element() };
        let label = format!("{}, {}, {}", plugin.name, plugin.maker, plugin.kind.name());
        let id = format!("choose-{}-{}", plugin.kind.name(), plugin.id);
        let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| this.pick(&plugin, window, cx);
        self.pressable(id, Role::Button, label, press, cx)
            // the arrow keys go through them
            .tab_stop(false)
            .w_full()
            .h(px(CHOICE))
            .rounded(px(5.))
            .when(marked, |d| d.bg(rgb(HIGHLIGHT)))
            .hover(|s| s.bg(rgb(HIGHLIGHT)))
            .child(content)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use busmix_io::{Kind, Unusable};

    #[test]
    fn searching_finds_names_and_makers() {
        let plugin = |kind, name: &str, maker: &str| FoundPlugin {
            kind,
            id: name.into(),
            name: name.into(),
            maker: maker.into(),
            path: String::new(),
            version: String::new(),
        };
        let broken =
            Unusable { kind: Kind::Vst3, name: "Old Filter".into(), problem: "Made for Intel Macs only".into() };
        let plugins = vec![plugin(Kind::Vst3, "LoudMax", "Thomas Mundt"), plugin(Kind::AudioUnit, "AUDelay", "Apple")];
        let found = Found { plugins, unusable: vec![broken], ..Default::default() };
        let names = |search: &str| -> Vec<String> {
            let name = |c| match c {
                Choice::Plugin(p) => p.name,
                Choice::Title => "-".into(),
                Choice::Unusable { name, .. } => name,
            };
            matching(&found, search).into_iter().map(name).collect()
        };
        assert_eq!(names(""), ["LoudMax", "AUDelay", "-", "Old Filter"]);
        assert_eq!(names("mundt LOUD "), ["LoudMax"]);
        assert_eq!(names("apple"), ["AUDelay"]);
        assert_eq!(names("filter"), ["-", "Old Filter"]);
        assert!(names("nothing").is_empty());
    }
}

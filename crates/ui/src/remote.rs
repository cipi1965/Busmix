//! Remote control: its settings, and the panel for them.

use crate::effects::drawn_switch;
use crate::field::{Ended, Field};
use crate::look::*;
use crate::mixer::Mixer;
use crate::plugins::line;
use busmix_io::Session;
use busmix_remote::{Remote, Settings, Status};
use gpui::{
    Anchor, AnyElement, ClipboardItem, Context, Div, Entity, FocusHandle, IntoElement, Role, SharedString, Toggled,
    Window, anchored, deferred, div, prelude::*, px, rgb,
};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const WIDTH: f32 = 340.0;
/// Around a panel
const MARGIN: f32 = 8.0;
/// Where the values start
const LABEL: f32 = 104.0;
/// Meters per second to choose from
const RATES: [u32; 4] = [5, 10, 25, 50];

/// What can be typed
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Setting {
    Port,
    Password,
}

impl Setting {
    fn name(self) -> &'static str {
        match self {
            Setting::Port => "Port",
            Setting::Password => "Password",
        }
    }
    fn id(self) -> &'static str {
        match self {
            Setting::Port => "remote-port",
            Setting::Password => "remote-password",
        }
    }
}

/// The server with its settings. They're kept beside the setup, if that is.
pub struct Control {
    remote: Remote,
    file: Option<PathBuf>,
    pub settings: Settings,
    pub status: Status,
    /// Why the settings couldn't be read or kept
    problem: Option<String>,
    /// This computer, as others see it
    address: Option<IpAddr>,
    editing: Option<(Setting, Entity<Field>)>,
    /// What's wrong with what was typed last
    wrong: Option<(Setting, String)>,
}

impl Control {
    pub fn new(session: Arc<Session>, setup: Option<&Path>) -> Self {
        let file = setup.map(Settings::beside);
        let loaded = file.as_deref().map_or_else(|| Ok(Settings::default()), Settings::load);
        let problem = loaded.as_ref().err().cloned();
        // off, if they can't be read
        let settings = loaded.unwrap_or_default();
        let remote = Remote::start(session, settings.clone());
        let status = Status::default();
        Self { remote, file, settings, status, problem, address: None, editing: None, wrong: None }
    }
    pub fn update(&mut self) {
        self.status = self.remote.status();
    }
    /// Takes what's being typed, as the panel closes.
    pub fn finish(&self, cx: &mut Context<Mixer>) {
        if let Some((_, field)) = &self.editing {
            field.update(cx, |field, cx| field.end(true, cx));
        }
    }
    /// Looks up what the panel shows.
    pub fn look(&mut self) {
        (self.address, self.wrong) = (busmix_remote::address(), None);
    }
    fn change(&mut self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
        self.remote.set(self.settings.clone());
        self.problem = self.file.as_ref().and_then(|f| self.settings.save(f).err());
        self.look();
    }
    fn typed(&mut self, what: Setting, text: &str) {
        let checked = match what {
            Setting::Port => {
                let port = text.parse().map_err(|_| "The port can be 1024 to 65535".to_owned());
                port.and_then(|p| Settings::check_port(p).map(|()| p)).map(|p| self.change(|s| s.port = p))
            }
            Setting::Password => Settings::check_password(text).map(|()| self.change(|s| s.password = text.to_owned())),
        };
        self.wrong = checked.err().map(|e| (what, e));
    }
    /// For the button, and whether something is wrong
    pub fn summary(&self) -> (String, bool) {
        if !self.settings.on {
            return ("Remote: off".into(), self.problem.is_some());
        }
        match self.status.clients.len() {
            _ if self.status.problem.is_some() => ("Remote: not on".into(), true),
            0 => ("Remote: on".into(), self.problem.is_some()),
            n => (format!("Remote: {n} connected"), self.problem.is_some()),
        }
    }
}

pub fn small(text: impl Into<SharedString>, colour: u32) -> Div {
    div().text_size(px(11.)).line_height(px(13.)).text_color(rgb(colour)).child(text.into())
}

/// A part of a panel, between lines
pub fn part() -> Div {
    div().flex_none().px(px(15.)).py(px(12.)).flex().flex_col()
}

impl Mixer {
    /// The height a panel over the window can have
    pub fn room(&self) -> f32 {
        self.height - 2.0 * MARGIN
    }
}

/// The panel of a button at the bottom of the window. What has no room is scrolled to.
pub fn foot_panel(
    id: &'static str,
    name: &'static str,
    focus: &FocusHandle,
    parts: Vec<AnyElement>,
    room: f32,
) -> AnyElement {
    let panel = div()
        .id(id)
        .role(Role::Dialog)
        .aria_label(name)
        .track_focus(focus)
        .tab_stop(true)
        .occlude()
        .w(px(WIDTH))
        .max_h(px(room))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(POPUP_BORDER))
        .shadow_lg()
        .bg(rgb(POPUP))
        .text_color(rgb(TEXT))
        .text_size(px(12.))
        .children(parts);
    // at the bottom of the window it opens upwards
    let panel = anchored().anchor(Anchor::BottomLeft).snap_to_window_with_margin(px(MARGIN)).child(panel);
    deferred(panel).with_priority(2).into_any_element()
}

fn row(name: &'static str) -> Div {
    div().h(px(26.)).flex().items_center().child(div().flex_none().w(px(LABEL)).text_color(rgb(SECONDARY)).child(name))
}

impl Mixer {
    fn edit_remote(&mut self, what: Setting, window: &mut Window, cx: &mut Context<Self>) {
        let text = match what {
            Setting::Port => self.remote.settings.port.to_string(),
            Setting::Password => self.remote.settings.password.clone(),
        };
        let field = cx.new(|cx| Field::new(&text, what.name(), window, cx));
        cx.subscribe_in(&field, window, move |this, field, ended, window, cx| {
            if let Ended::With(new) = ended {
                // not changed, everyone stays connected
                if *new == text { this.remote.wrong = None } else { this.remote.typed(what, new) }
            }
            // another one may have been started by the click that ended this one
            if this.remote.editing.as_ref().is_some_and(|(_, now)| now == field) {
                let had_keyboard = field.read(cx).is_focused(window);
                this.remote.editing = None;
                if let Some(menu) = this.menu.as_ref().filter(|_| had_keyboard) {
                    window.focus(&menu.focus.clone(), cx);
                }
            }
            cx.notify();
        })
        .detach();
        self.remote.editing = Some((what, field));
        cx.notify();
    }

    /// A value to click and then type
    fn remote_field(&self, what: Setting, text: String, width: f32, cx: &mut Context<Self>) -> Div {
        let content = match &self.remote.editing {
            Some((now, field)) if *now == what => div().py(px(2.)).child(field.clone()).into_any_element(),
            _ => self
                .pressable(
                    what.id().into(),
                    Role::Button,
                    format!("{}: {text}. Changes it", what.name()),
                    move |this, window, cx| this.edit_remote(what, window, cx),
                    cx,
                )
                .cursor_text()
                .h(px(26.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(POPUP_BORDER))
                .focus_visible(|s| s.border_color(rgb(PHYSICAL.0)))
                .bg(rgb(WINDOW))
                .child(div().min_w_0().truncate().child(text))
                .into_any_element(),
        };
        div().flex_none().w(px(width)).child(content)
    }

    fn remote_switch(
        &self,
        id: &str,
        name: &str,
        on: bool,
        change: fn(&mut Settings),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.remote.change(change);
            cx.notify();
        };
        drawn_switch(self.pressable(id.into(), Role::Switch, name.into(), press, cx), on)
    }

    fn remote_rates(&self, now: u32, cx: &mut Context<Self>) -> Div {
        let rates = RATES.map(|rate| {
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.remote.change(|s| s.meters = rate);
                cx.notify();
            };
            let on = rate == now;
            let label = format!("Meters: {rate} per second");
            self.pressable(format!("remote-meters-{rate}"), Role::RadioButton, label, press, cx)
                .aria_toggled(if on { Toggled::True } else { Toggled::False })
                .w(px(28.))
                .h(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .text_size(px(11.))
                .when(on, |d| d.bg(rgb(LIT.0)).text_color(rgb(LIT.1)).font_weight(gpui::FontWeight::SEMIBOLD))
                .when(!on, |d| d.hover(|s| s.bg(rgb(HIGHLIGHT))))
                .focus_visible(|s| s.border_1().border_color(rgb(PHYSICAL.0)))
                .child(rate.to_string())
        });
        let rates = div()
            .flex_none()
            .h(px(24.))
            .p(px(1.))
            .flex()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .bg(rgb(WINDOW))
            .children(rates);
        row("Meters").child(rates).child(small("per second", SECONDARY).pl(px(8.)))
    }

    pub fn remote_panel(&self, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let Control { settings, status, problem, address, wrong, .. } = &self.remote;
        let wrong = |what| {
            let wrong = wrong.as_ref().filter(|(at, _)| *at == what).map(|(_, why)| why.clone());
            // whether it's free is only known when it's tried
            let taken = status.problem.clone().filter(|_| what == Setting::Port);
            wrong.or(taken).map(|why| small(why, PROBLEM).pl(px(LABEL)).pt(px(3.)).pb(px(2.)))
        };
        let head = div()
            .flex()
            .items_center()
            .justify_between()
            .child(div().text_size(px(13.)).font_weight(gpui::FontWeight::SEMIBOLD).child("Remote control"))
            .child(self.remote_switch("remote-on", "Remote control", settings.on, |s| s.on = !s.on, cx));
        let about = "Lets Bitfocus Companion and other controllers set levels, mutes and routes.";
        let first = part().gap(px(8.)).child(head).child(small(about, SECONDARY).max_w(px(250.)));
        let first = first.children(problem.clone().map(|p| small(p, PROBLEM)));
        let mut parts = vec![first.into_any_element()];
        if settings.on {
            let here = match address.filter(|_| settings.network) {
                Some(address) => address.to_string(),
                None if settings.network => "Not in a network".into(),
                None => "127.0.0.1".into(),
            };
            let network = |s: &mut Settings| s.network = !s.network;
            let mut middle = part()
                .gap(px(4.))
                .child(row("Address").child(here))
                .child(row("Port").child(self.remote_field(Setting::Port, settings.port.to_string(), 70., cx)))
                .children(wrong(Setting::Port))
                .child(self.remote_rates(settings.meters, cx))
                .child(div().h(px(28.)).flex().items_center().justify_between().child("Allow other computers").child(
                    self.remote_switch("remote-network", "Allow other computers", settings.network, network, cx),
                ));
            if settings.network {
                let copy = |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    cx.write_to_clipboard(ClipboardItem::new_string(this.remote.settings.password.clone()));
                };
                let copy = self
                    .pressable("remote-copy".into(), Role::Button, "Copy the password".into(), copy, cx)
                    .flex_1()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(rgb(HIGHLIGHT))
                    .focus_visible(|s| s.border_color(rgb(PHYSICAL.0)))
                    .hover(|s| s.opacity(0.85))
                    .bg(rgb(HIGHLIGHT))
                    .text_size(px(11.))
                    .child("Copy");
                let password = self.remote_field(Setting::Password, settings.password.clone(), 136., cx);
                let warning = "Only turn this on in networks you trust: apart from the password, what's sent isn't \
                               encrypted.";
                middle = middle
                    .child(row("Password").child(password).child(div().w(px(8.)).flex_none()).child(copy))
                    .children(wrong(Setting::Password))
                    .child(small(warning, SECONDARY).pt(px(4.)));
            } else {
                middle = middle.child(small("Now only programs on this computer can connect.", SECONDARY));
            }
            let who = status.clients.iter().map(|c| {
                let from = if c.address.is_loopback() { "This computer".into() } else { c.address.to_string() };
                div()
                    .flex_none()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(div().flex_none().ml(px(1.)).size(px(6.)).rounded(px(3.)).bg(rgb(METER[0])))
                    .child(div().flex_1().min_w_0().truncate().child(c.name.clone()))
                    .child(small(from, SECONDARY).flex_none())
                    .into_any_element()
            });
            let mut who: Vec<AnyElement> = who.collect();
            if who.is_empty() {
                who.push(div().h(px(22.)).flex().items_center().child("Nobody").into_any_element());
            }
            let who = div().id("remote-clients").max_h(px(110.)).overflow_y_scroll().flex().flex_col().children(who);
            let last = part().gap(px(4.)).child(small("Connected", SECONDARY)).child(who);
            parts.extend([line().into_any_element(), middle.into_any_element()]);
            parts.extend([line().into_any_element(), last.into_any_element()]);
        }
        foot_panel("remote-panel", "Remote control", focus, parts, self.room())
    }
}

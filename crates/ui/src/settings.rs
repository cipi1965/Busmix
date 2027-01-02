//! The panel behind Settings: opening with the computer, the close button, how far up faders go, the system's
//! output and updates. From the
//! design (FigCraft, "Open at login" and "Settings and updates").

use crate::effects::drawn_switch;
use crate::hearing;
use crate::login::{Choices, State};
use crate::look::*;
use crate::mixer::{List, Mixer};
use crate::plugins::line;
use crate::remote::{foot_panel, part, small};
use crate::updates;
use busmix_io::Faders;
use gpui::{
    AnyElement, Context, Div, FocusHandle, FontWeight, IntoElement, Role, Stateful, Toggled, Window, div, prelude::*,
    px, rgb,
};

/// Where it goes on without a window
const PLACE: &str = if cfg!(windows) { "tray" } else { "menu bar" };

fn title(text: &'static str) -> Div {
    div().text_size(px(13.)).line_height(px(16.)).font_weight(FontWeight::SEMIBOLD).child(text)
}
/// What one of several is chosen from
fn choice() -> Div {
    let row = div().p(px(1.)).flex().rounded(px(5.)).border_1();
    row.border_color(rgb(POPUP_BORDER)).bg(rgb(WINDOW))
}

/// A button that shows what's chosen and opens a list
pub fn opener(button: Stateful<Div>, now: String) -> Stateful<Div> {
    button
        .h(px(24.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .bg(rgb(HIGHLIGHT))
        .hover(|s| s.opacity(0.85))
        .focus_visible(|s| s.border_1().border_color(rgb(PHYSICAL.0)))
        .child(div().min_w_0().truncate().child(now))
}

impl Mixer {
    fn chosen(
        &self,
        id: String,
        name: String,
        label: String,
        on: bool,
        choose: impl Fn(&mut Self) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            choose(this);
            cx.notify();
        };
        self.pressable(id, Role::RadioButton, label, press, cx)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .flex_1()
            .h(px(20.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(3.))
            .text_size(px(11.))
            .when(on, |d| d.bg(rgb(LIT.0)).text_color(rgb(LIT.1)).font_weight(FontWeight::SEMIBOLD))
            .when(!on, |d| d.hover(|s| s.bg(rgb(HIGHLIGHT))))
            .focus_visible(|s| s.border_1().border_color(rgb(PHYSICAL.0)))
            .child(name)
    }

    fn login_choice(&self, id: &str, name: String, to: Choices, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let on = self.login.choices == to;
        self.chosen(id.into(), name.clone(), name, on, move |this| this.login.choose(to), cx)
    }

    /// A title with a switch
    pub fn headed(
        &self,
        id: &str,
        name: &'static str,
        on: bool,
        turn: impl Fn(&mut Self) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let turn = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            turn(this);
            cx.notify();
        };
        let switch = drawn_switch(self.pressable(id.into(), Role::Switch, name.into(), turn, cx), on);
        div().flex().items_center().justify_between().child(title(name)).child(switch)
    }

    fn login_part(&self, state: State, cx: &mut Context<Self>) -> Div {
        let on = state == State::On;
        let head = self.headed("login-on", "Open at login", on, |this| this.login.turn(), cx);
        let when = if cfg!(windows) { "sign in to Windows" } else { "log in to your Mac" };
        let now = self.login.choices;
        let shows = |login_shows| Choices { login_shows, ..now };
        let start = on.then(|| {
            choice()
                .child(self.login_choice("login-hidden", format!("Start in the {PLACE}"), shows(false), cx))
                .child(self.login_choice("login-window", "Show the window".into(), shows(true), cx))
        });
        let barred = (state == State::Barred).then(|| small("Allow Busmix in System Settings, Login Items", PROBLEM));
        let about = small(format!("Starts mixing when you {when}."), SECONDARY);
        part().gap(px(8.)).child(head).child(about).children(start).children(barred)
    }

    fn close_part(&self, cx: &mut Context<Self>) -> Div {
        let now = self.login.choices;
        let hides = |close_hides| Choices { close_hides, ..now };
        let close = choice()
            .child(self.login_choice("close-hides", format!("Hide to the {PLACE}"), hides(true), cx))
            .child(self.login_choice("close-quits", "Quit Busmix".into(), hides(false), cx));
        let then = match now.close_hides {
            true if cfg!(windows) => "The mixer goes on. Open or quit it from its tray icon.",
            true => "The mixer goes on. Open or quit it from the menu bar.",
            false => "The mixer stops, and so does all its sound.",
        };
        // from this part or the one before
        let wrong = self.login.problem.clone().map(|w| small(w, PROBLEM));
        part().gap(px(8.)).child(title("The close button")).child(close).child(small(then, SECONDARY)).children(wrong)
    }

    fn faders_part(&self, cx: &mut Context<Self>) -> Div {
        let now = self.controls().most();
        let all = Faders::MOST.map(|most| {
            let choose = move |this: &mut Self| this.problem = this.session.set_faders(Faders { most }).err();
            let (id, label) = (format!("faders-{most}"), format!("Faders go up to {most:+} dB"));
            self.chosen(id, format!("{most:+}"), label, most == now, choose, cx).into_any_element()
        });
        let about = small("The most a strip's fader makes it louder, in dB.", SECONDARY);
        part().gap(px(8.)).child(title("Faders")).child(choice().children(all)).child(about)
    }

    /// Only where all applications get their microphone through the mixer while some record a bus
    fn microphone_part(&self, cx: &mut Context<Self>) -> Div {
        const TITLE: &str = "Microphone for all other applications";
        let name = &self.other_microphone;
        let open = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(List::OtherMicrophone, window, cx);
        };
        let button = self.pressable("other-microphone".into(), Role::Button, format!("{TITLE}: {name}"), open, cx);
        let button = opener(button, name.clone()).w(px(220.));
        let about = "While a bus has applications, \"Busmix Microphone\" is the Mac's default input. It passes this one \
                     on to all others. Without such applications, or when Busmix quits, the default is as before.";
        part().gap(px(8.)).child(title(TITLE)).child(button).child(small(about, SECONDARY))
    }

    fn updates_part(&self, state: &updates::State, cx: &mut Context<Self>) -> Div {
        let to = !state.on;
        let turn = move |this: &mut Self| {
            updates::set(to);
            this.updates = updates::state();
        };
        let head = self.headed("updates-on", "Updates", state.on, turn, cx);
        let version = env!("CARGO_PKG_VERSION");
        let (now, button) = match (&state.found, &state.checked) {
            (Some(found), _) => (format!("Busmix {found} is available, you have {version}"), "Update"),
            (None, Some(when)) => (format!("Busmix {version}, checked {when}"), "Check now"),
            (None, None) => (format!("Busmix {version}, not checked yet"), "Check now"),
        };
        let button = self
            .check_button("updates-check", button.into(), state.found.is_some(), cx)
            .h(px(24.))
            .px(px(8.))
            .text_size(px(11.));
        let row = div().flex().items_center().justify_between().gap(px(8.));
        let row = row.child(small(now, TEXT).min_w_0().truncate()).child(button);
        let stops =
            state.found.as_ref().map(|_| small("Installing it stops the sound until Busmix opens again.", SECONDARY));
        let about = small("Looks for a new version once a day.", SECONDARY);
        part().gap(px(8.)).child(head).child(about).child(row).children(stops)
    }

    /// Opens the window of Sparkle or WinSparkle
    fn check_button(&self, id: &str, text: String, lit: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        self.pressable(id.into(), Role::Button, text.clone(), |_, _, _| updates::check(), cx)
            .flex_none()
            .flex()
            .items_center()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(if lit { LIT.0 } else { HIGHLIGHT }))
            .bg(rgb(if lit { LIT.0 } else { HIGHLIGHT }))
            .text_color(rgb(if lit { LIT.1 } else { TEXT }))
            .when(lit, |d| d.font_weight(FontWeight::MEDIUM))
            .hover(|s| s.opacity(0.85))
            .focus_visible(|s| s.border_color(rgb(PHYSICAL.0)))
            .child(text)
    }

    /// At the bottom of the window, once there's a new version
    pub fn update_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let found = self.updates.as_ref()?.found.as_ref()?;
        Some(self.check_button("update", format!("Update to {found}"), true, cx).h(px(21.)).px(px(6.)))
    }

    pub fn settings_panel(&self, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let mut parts: Vec<_> = self.login.state.map(|state| self.login_part(state, cx)).into_iter().collect();
        parts.extend([self.close_part(cx), self.faders_part(cx), self.output_part(cx)]);
        parts.extend(hearing::PASSES.then(|| self.microphone_part(cx)));
        parts.extend(self.updates.as_ref().map(|state| self.updates_part(state, cx)));
        let mut all = vec![];
        for (n, part) in parts.into_iter().enumerate() {
            all.extend((n > 0).then(|| line().into_any_element()));
            all.push(part.into_any_element());
        }
        foot_panel("settings-panel", "Settings", focus, all, self.room())
    }
}

//! Opening with the computer, and what the close button does: the panel for both, from the design (FigCraft, "Open at
//! login").

use crate::effects::drawn_switch;
use crate::look::*;
use crate::mixer::Mixer;
use crate::plugins::line;
use crate::remote::{foot_panel, part, small};
use busmix_io::files;
use gpui::{AnyElement, Context, FocusHandle, IntoElement, Role, Toggled, Window, div, prelude::*, px, rgb};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
pub use system::{set, state};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Off,
    On,
    /// Turned off in the Mac's settings: only there it can be turned on again
    #[cfg_attr(windows, allow(dead_code, reason = "Windows has nothing like it"))]
    Barred,
}

/// Next to the setup: it belongs to the computer
const FILE: &str = "window.toml";
/// Where it goes on without a window
const PLACE: &str = if cfg!(windows) { "tray" } else { "menu bar" };

/// What it was the last time someone looked
pub struct Login {
    /// None if this program can't be opened at login
    pub state: Option<State>,
    pub choices: Choices,
    file: Option<PathBuf>,
    problem: Option<String>,
}

/// What's kept
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Choices {
    /// Whether the mixer goes on when its window is closed
    pub close_hides: bool,
    /// Whether it opens at login with its window
    pub login_shows: bool,
}

impl Default for Choices {
    /// Closing does what it did before there was a choice.
    fn default() -> Self {
        Self { close_hides: !cfg!(windows), login_shows: false }
    }
}

impl Login {
    pub fn new(setup: Option<&Path>) -> Self {
        let file = setup.map(|s| s.with_file_name(FILE));
        let loaded = file.as_deref().map_or_else(|| Ok(Choices::default()), load);
        let problem = loaded.as_ref().err().cloned();
        Self { state: state(), choices: loaded.unwrap_or_default(), file, problem }
    }
    /// Looks again. Whether it changed.
    pub fn found(&mut self, state: Option<State>) -> bool {
        std::mem::replace(&mut self.state, state) != state
    }
    fn turn(&mut self) {
        self.problem = set(self.state != Some(State::On)).err();
        self.state = state();
    }
    fn choose(&mut self, choices: Choices) {
        self.choices = choices;
        let save = |f: &PathBuf| files::write(f, &toml::to_string(&choices).map_err(|e| e.to_string())?);
        self.problem = self.file.as_ref().and_then(|f| save(f).err());
    }
    pub fn summary(&self) -> &'static str {
        if self.state == Some(State::On) { "Open at login: on" } else { "Open at login: off" }
    }
}

fn load(file: &Path) -> Result<Choices, String> {
    let explain = |e: String| format!("{}: {e}", file.display());
    match std::fs::read_to_string(file) {
        Ok(text) => toml::from_str(&text).map_err(|e| explain(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Choices::default()),
        Err(e) => Err(explain(e.to_string())),
    }
}

impl Mixer {
    /// One of two in a row
    fn login_choice(
        &self,
        id: &str,
        name: String,
        choices: Choices,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let on = self.login.choices == choices;
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.login.choose(choices);
            cx.notify();
        };
        self.pressable(id.into(), Role::RadioButton, name.clone(), press, cx)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .flex_1()
            .h(px(20.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(3.))
            .text_size(px(11.))
            .when(on, |d| d.bg(rgb(LIT.0)).text_color(rgb(LIT.1)).font_weight(gpui::FontWeight::SEMIBOLD))
            .when(!on, |d| d.hover(|s| s.bg(rgb(HIGHLIGHT))))
            .focus_visible(|s| s.border_1().border_color(rgb(PHYSICAL.0)))
            .child(name)
    }

    pub fn login_panel(&self, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let title = |text| div().text_size(px(13.)).font_weight(gpui::FontWeight::SEMIBOLD).child(text);
        let turn = |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.login.turn();
            cx.notify();
        };
        let switch = self.pressable("login-on".into(), Role::Switch, "Open at login".into(), turn, cx);
        let switch = drawn_switch(switch, self.login.state == Some(State::On));
        let head = div().flex().items_center().justify_between().child(title("Open at login")).child(switch);
        let when = if cfg!(windows) { "sign in to Windows" } else { "log in to your Mac" };
        let about = format!("Starts mixing when you {when}.");
        let barred =
            (self.login.state == Some(State::Barred)).then_some("Allow Busmix in System Settings, Login Items");
        let wrong = self.login.problem.clone().or(barred.map(Into::into));
        let choice = || {
            let row = div().p(px(1.)).flex().rounded(px(5.)).border_1();
            row.border_color(rgb(POPUP_BORDER)).bg(rgb(WINDOW))
        };
        let now = self.login.choices;
        let shows = |login_shows| Choices { login_shows, ..now };
        let hides = |close_hides| Choices { close_hides, ..now };
        let start = (self.login.state == Some(State::On)).then(|| {
            choice()
                .child(self.login_choice("login-hidden", format!("Start in the {PLACE}"), shows(false), cx))
                .child(self.login_choice("login-window", "Show the window".into(), shows(true), cx))
        });
        let first = part().gap(px(8.)).child(head).child(small(about, SECONDARY)).children(start);
        let first = first.children(wrong.map(|w| small(w, PROBLEM)));
        let close = choice()
            .child(self.login_choice("close-hides", format!("Hide to the {PLACE}"), hides(true), cx))
            .child(self.login_choice("close-quits", "Quit Busmix".into(), hides(false), cx));
        let then = match now.close_hides {
            true if cfg!(windows) => "The mixer goes on. Open or quit it from its tray icon.",
            true => "The mixer goes on. Open or quit it from the menu bar.",
            false => "The mixer stops, and so does all its sound.",
        };
        let last = part().gap(px(8.)).child(title("The close button")).child(close).child(small(then, SECONDARY));
        let parts = vec![first.into_any_element(), line().into_any_element(), last.into_any_element()];
        foot_panel("login-panel", "Open at login", focus, parts)
    }
}

/// Neither tests nor pictures change what this computer does.
#[cfg(any(test, feature = "pictures"))]
mod system {
    use super::State;
    use std::sync::Mutex;

    static NOW: Mutex<State> = Mutex::new(State::Off);

    pub fn state() -> Option<State> {
        Some(*NOW.lock().unwrap())
    }
    pub fn set(on: bool) -> Result<(), String> {
        *NOW.lock().unwrap() = if on { State::On } else { State::Off };
        Ok(())
    }
}

/// Only an app in a bundle can.
#[cfg(all(target_os = "macos", not(any(test, feature = "pictures"))))]
mod system {
    use super::State;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSBundle, NSError};

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {}

    /// SMAppServiceStatus
    const ENABLED: isize = 1;
    const NEEDS_APPROVAL: isize = 2;

    fn service() -> Option<Retained<AnyObject>> {
        NSBundle::mainBundle().bundleIdentifier()?;
        let class = AnyClass::get(c"SMAppService")?;
        // SAFETY: as declared in SMAppService.h
        unsafe { msg_send![class, mainAppService] }
    }

    pub fn state() -> Option<State> {
        let service = service()?;
        // SAFETY: as above
        Some(match unsafe { msg_send![&*service, status] } {
            ENABLED => State::On,
            NEEDS_APPROVAL => State::Barred,
            _ => State::Off,
        })
    }

    pub fn set(on: bool) -> Result<(), String> {
        let service = service().ok_or("Only Busmix.app can open at login")?;
        // SAFETY: as above
        let result: Result<(), Retained<NSError>> = unsafe {
            if on {
                msg_send![&*service, registerAndReturnError: _]
            } else {
                msg_send![&*service, unregisterAndReturnError: _]
            }
        };
        if on
            && state() == Some(State::Barred)
            && let Some(class) = AnyClass::get(c"SMAppService")
        {
            // SAFETY: as above
            let _: () = unsafe { msg_send![class, openSystemSettingsLoginItems] };
            // the panel says what to do there
            return Ok(());
        }
        result.map_err(|e| e.localizedDescription().to_string())
    }
}

#[cfg(all(windows, not(any(test, feature = "pictures"))))]
mod system {
    use super::State;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };
    use windows::core::{HSTRING, PCWSTR, w};

    const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    /// What was chosen in Task Manager
    const APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
    const NAME: PCWSTR = w!("Busmix");

    fn command() -> Result<String, String> {
        let program = std::env::current_exe().map_err(|e| e.to_string())?;
        Ok(format!("\"{}\" --login", program.display()))
    }

    pub fn state() -> Option<State> {
        let command = command().ok()?;
        let mut text = [0u16; 1024];
        let mut size = size_of_val(&text) as u32;
        // SAFETY: the sizes are those of the buffers
        let there = unsafe {
            let to = Some(text.as_mut_ptr().cast());
            RegGetValueW(HKEY_CURRENT_USER, RUN, NAME, RRF_RT_REG_SZ, None, to, Some(&mut size))
        };
        let text = String::from_utf16_lossy(&text[..(size as usize / 2).min(text.len())]);
        if there.is_err() || !text.trim_end_matches('\0').eq_ignore_ascii_case(&command) {
            return Some(State::Off);
        }
        let mut approved = [0u8; 64];
        let mut size = approved.len() as u32;
        // SAFETY: as above
        let there = unsafe {
            let to = Some(approved.as_mut_ptr().cast());
            RegGetValueW(HKEY_CURRENT_USER, APPROVED, NAME, RRF_RT_REG_BINARY, None, to, Some(&mut size))
        };
        // odd: turned off
        Some(if there.is_ok() && approved[0] & 1 == 1 { State::Off } else { State::On })
    }

    pub fn set(on: bool) -> Result<(), String> {
        let check = |result: WIN32_ERROR| match result {
            ERROR_FILE_NOT_FOUND => Ok(()),
            other => other.ok().map_err(|e| e.message()),
        };
        // SAFETY: the size is that of the text, with the 0 at its end
        unsafe {
            // without it, it's on
            check(RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, NAME))?;
            if !on {
                return check(RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME));
            }
            let command = HSTRING::from(command()?);
            let size = (command.len() as u32 + 1) * 2;
            check(RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(command.as_ptr().cast()), size))
        }
    }
}

/// Whether the system started the app at login. Only known while it starts.
#[cfg(target_os = "macos")]
pub fn started_it() -> bool {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};

    let code = |c: &[u8; 4]| u32::from_be_bytes(*c);
    let Some(class) = AnyClass::get(c"NSAppleEventManager") else { return false };
    // SAFETY: as declared in NSAppleEventManager.h and NSAppleEventDescriptor.h; messages to nil give 0
    unsafe {
        let manager: Option<Retained<AnyObject>> = msg_send![class, sharedAppleEventManager];
        let Some(manager) = manager else { return false };
        let event: Option<Retained<AnyObject>> = msg_send![&*manager, currentAppleEvent];
        let Some(event) = event else { return false };
        // keyAEPropData, keyAELaunchedAsLogInItem
        let why: Option<Retained<AnyObject>> = msg_send![&*event, paramDescriptorForKeyword: code(b"prdt")];
        let Some(why) = why else { return false };
        let why: u32 = msg_send![&*why, enumCodeValue];
        why == code(b"lgit")
    }
}

/// For the menus
pub fn toggle() {
    if let Err(e) = set(state() != Some(State::On)) {
        eprintln!("busmix-ui: opening at login: {e}");
    }
}

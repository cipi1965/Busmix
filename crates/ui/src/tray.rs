//! The icon in Windows' tray and its menu, from the design (FigCraft, "Open at login"). It stays when the window is
//! closed. The menu is made anew each time it opens.
#![cfg(windows)]

use crate::login::{self, State};
use crate::mixer::problems;
use crate::updates;
use busmix_io::Session;
use busmix_io::engine::INPUTS;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, FindWindowW, GWLP_USERDATA, GetCursorPos, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowThreadProcessId, HICON, HMENU, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, MF_CHECKED, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON,
    SetForegroundWindow, SetMenuDefaultItem, SetWindowLongPtrW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
    WS_OVERLAPPED,
};
use windows::core::{HSTRING, PCWSTR, w};

const CLASS: PCWSTR = w!("BusmixTray");
/// From the icon
const ICON: u32 = WM_APP + 1;
/// From Busmix when it's started again
const SHOW: u32 = WM_APP + 2;

/// What the menu's lines do; those from MUTE on mute the inputs, then the buses
const OPEN: usize = 1;
const LOGIN: usize = 2;
const QUIT: usize = 3;
const UPDATE: usize = 4;
const MUTE: usize = 100;

/// The window of this program's icon, or 0
static WINDOW: AtomicIsize = AtomicIsize::new(0);

struct Inner {
    /// The icon mustn't keep it: its devices have to close before the program ends, or drivers never let go of it
    session: Weak<Session>,
    open: Box<dyn Fn()>,
    quit: Box<dyn Fn()>,
    icon: HICON,
    /// Windows' message when there's a new taskbar, which has none of the icons
    taskbar: u32,
    window: Cell<HWND>,
    there: Cell<bool>,
    menu: Cell<bool>,
    tip: Cell<String>,
}

pub struct Tray(Rc<Inner>);

/// Shows the window of a Busmix that already runs, if it has an icon.
pub fn show_running(open: bool) -> bool {
    // SAFETY: calls without memory of ours, except for the ID
    unsafe {
        let Ok(window) = FindWindowW(CLASS, None) else { return false };
        if open {
            let mut process = 0;
            GetWindowThreadProcessId(window, Some(&mut process));
            let _ = AllowSetForegroundWindow(process);
            return PostMessageW(window, SHOW, WPARAM(0), LPARAM(0)).is_ok();
        }
        true
    }
}

/// Ends this program as the menu does, from any thread.
#[cfg_attr(any(test, feature = "pictures"), allow(dead_code, reason = "they don't update"))]
pub fn quit_running() {
    let window = HWND(WINDOW.load(Relaxed) as _);
    if !window.is_invalid() {
        // SAFETY: if the window is gone, it fails
        let _ = unsafe { PostMessageW(window, WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

impl Tray {
    /// `open` and `quit` are called while Windows waits, so what they do has to come later.
    pub fn new(session: Arc<Session>, open: impl Fn() + 'static, quit: impl Fn() + 'static) -> Option<Self> {
        // SAFETY: the window has a pointer to `inner` until it's destroyed, before that goes
        unsafe {
            let program = GetModuleHandleW(None).ok()?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(message),
                hInstance: program.into(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassW(&class);
            let size = [SM_CXSMICON, SM_CYSMICON].map(|m| GetSystemMetrics(m));
            // the program's own, see build.rs
            let icon = LoadImageW(program, PCWSTR(1 as _), IMAGE_ICON, size[0], size[1], LR_DEFAULTCOLOR);
            let inner = Rc::new(Inner {
                session: Arc::downgrade(&session),
                open: Box::new(open),
                quit: Box::new(quit),
                icon: icon.map(|i| HICON(i.0)).unwrap_or_default(),
                taskbar: RegisterWindowMessageW(w!("TaskbarCreated")),
                window: Cell::default(),
                there: Cell::default(),
                menu: Cell::default(),
                tip: Cell::default(),
            });
            // never shown. One only for messages wouldn't hear of a new taskbar.
            let style = WINDOW_EX_STYLE(0);
            let window =
                CreateWindowExW(style, CLASS, w!("Busmix"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, program, None);
            let window = window.ok()?;
            inner.window.set(window);
            WINDOW.store(window.0 as isize, Relaxed);
            SetWindowLongPtrW(window, GWLP_USERDATA, Rc::as_ptr(&inner) as isize);
            let tray = Self(inner);
            tray.update();
            Some(tray)
        }
    }

    /// Says what's wrong, and puts the icon there if it isn't: at login, the taskbar may come later.
    pub fn update(&self) {
        let Some(session) = self.0.session.upgrade() else { return };
        let problems = problems(&session);
        let tip = if problems.is_empty() { "Busmix".into() } else { format!("Busmix\n{}", problems.join("\n")) };
        let last = self.0.tip.take();
        if last != tip || !self.0.there.get() {
            self.0.show(&tip);
        }
        self.0.tip.set(tip);
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let window = self.0.window.get();
        WINDOW.store(0, Relaxed);
        // SAFETY: the window is ours
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.0.data(""));
            SetWindowLongPtrW(window, GWLP_USERDATA, 0);
            let _ = DestroyWindow(window);
        }
    }
}

impl Inner {
    fn data(&self, tip: &str) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window.get(),
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: ICON,
            hIcon: self.icon,
            ..Default::default()
        };
        // the last stays 0
        let room = data.szTip.len() - 1;
        let mut at = 0;
        for c in tip.chars() {
            let mut units = [0; 2];
            let units = c.encode_utf16(&mut units);
            if at + units.len() > room {
                break;
            }
            data.szTip[at..at + units.len()].copy_from_slice(units);
            at += units.len();
        }
        data
    }

    fn show(&self, tip: &str) {
        let what = if self.there.get() { NIM_MODIFY } else { NIM_ADD };
        // SAFETY: the data is whole
        self.there.set(unsafe { Shell_NotifyIconW(what, &self.data(tip)) }.as_bool());
    }

    fn fill(&self, session: &Session, menu: HMENU) -> windows::core::Result<()> {
        let add = |flags, id, text: &str| {
            // a single & would underline what follows
            let text = HSTRING::from(text.replace('&', "&&"));
            // SAFETY: Windows copies the text
            unsafe { AppendMenuW(menu, flags, id, &text) }
        };
        let line = || add(MF_SEPARATOR, 0, "");
        let ticked = |on| if on { MF_STRING | MF_CHECKED } else { MF_STRING };
        let controls = session.controls();
        problems(session).iter().try_for_each(|p| add(MF_GRAYED, 0, p))?;
        add(MF_STRING, OPEN, "Open Busmix")?;
        // SAFETY: the menu is ours
        unsafe { SetMenuDefaultItem(menu, OPEN as u32, 0)? };
        line()?;
        let layout = session.layout();
        if !layout.inputs.is_empty() {
            add(MF_GRAYED, 0, "Muted inputs")?;
            for i in &layout.inputs {
                add(ticked(controls.inputs[i.index].level.mute.load(Relaxed)), MUTE + i.index, &i.name)?;
            }
            line()?;
        }
        if !layout.buses.is_empty() {
            add(MF_GRAYED, 0, "Muted buses")?;
            for b in &layout.buses {
                add(ticked(controls.buses[b.index].level.mute.load(Relaxed)), MUTE + INPUTS + b.index, &b.name)?;
            }
            line()?;
        }
        if let Some(state) = login::state() {
            add(ticked(state == State::On), LOGIN, "Open at login")?;
        }
        match updates::state().map(|u| u.found) {
            Some(Some(version)) => add(MF_STRING, UPDATE, &format!("Update to {version}…"))?,
            Some(None) => add(MF_STRING, UPDATE, "Check for updates…")?,
            None => {}
        }
        add(MF_STRING, QUIT, "Quit and stop mixing")
    }

    fn open_menu(&self) {
        // another click may come while it's open
        if self.menu.replace(true) {
            return;
        }
        // SAFETY: the menu and the window are ours
        let chosen = unsafe {
            let chosen = CreatePopupMenu().and_then(|menu| {
                let filled = self.session.upgrade().map_or(Ok(()), |s| self.fill(&s, menu));
                let mut at = POINT::default();
                let _ = GetCursorPos(&mut at);
                // else it wouldn't close with a click elsewhere
                let _ = SetForegroundWindow(self.window.get());
                let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
                let chosen = filled.map(|()| TrackPopupMenu(menu, flags, at.x, at.y, 0, self.window.get(), None).0);
                let _ = PostMessageW(self.window.get(), WM_NULL, WPARAM(0), LPARAM(0));
                let _ = DestroyMenu(menu);
                chosen
            });
            chosen.unwrap_or(0) as usize
        };
        self.menu.set(false);
        let Some(session) = self.session.upgrade() else { return };
        let controls = session.controls();
        match chosen {
            OPEN => (self.open)(),
            LOGIN => login::toggle(),
            QUIT => (self.quit)(),
            UPDATE => updates::check(),
            MUTE.. => {
                let place = chosen - MUTE;
                let level = match place.checked_sub(INPUTS) {
                    None => &controls.inputs[place].level,
                    Some(bus) => &controls.buses[bus].level,
                };
                level.mute.fetch_xor(true, Relaxed);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: the pointer is 0 or that of an Rc which is still there. While the menu is open the tray may go, but not
    // what's counted here.
    let inner = unsafe {
        let inner = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Inner;
        if inner.is_null() {
            return DefWindowProcW(window, message, w, l);
        }
        Rc::increment_strong_count(inner);
        Rc::from_raw(inner)
    };
    match message {
        ICON => match l.0 as u32 {
            WM_LBUTTONUP => (inner.open)(),
            WM_RBUTTONUP | WM_CONTEXTMENU => inner.open_menu(),
            _ => {}
        },
        SHOW => (inner.open)(),
        // from an installer or Task Manager, while there's no window
        WM_CLOSE => (inner.quit)(),
        // the next update puts it there
        _ if message == inner.taskbar => inner.there.set(false),
        // SAFETY: as Windows gave them
        _ => return unsafe { DefWindowProcW(window, message, w, l) },
    }
    LRESULT(0)
}

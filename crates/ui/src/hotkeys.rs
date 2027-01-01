//! Keys that work in every application. In the setup they're written like `ctrl-alt-m`.

use gpui::Keystroke;

/// Those with a name, and their codes on a Mac and on Windows
const NAMED: [(&str, &str, u32, u32); 31] = [
    ("space", "Space", 49, 0x20),
    ("up", "↑", 126, 0x26),
    ("down", "↓", 125, 0x28),
    ("left", "←", 123, 0x25),
    ("right", "→", 124, 0x27),
    ("home", "Home", 115, 0x24),
    ("end", "End", 119, 0x23),
    ("pageup", "Page Up", 116, 0x21),
    ("pagedown", "Page Down", 121, 0x22),
    ("enter", "Enter", 36, 0x0d),
    ("tab", "Tab", 48, 0x09),
    ("f1", "F1", 122, 0x70),
    ("f2", "F2", 120, 0x71),
    ("f3", "F3", 99, 0x72),
    ("f4", "F4", 118, 0x73),
    ("f5", "F5", 96, 0x74),
    ("f6", "F6", 97, 0x75),
    ("f7", "F7", 98, 0x76),
    ("f8", "F8", 100, 0x77),
    ("f9", "F9", 101, 0x78),
    ("f10", "F10", 109, 0x79),
    ("f11", "F11", 103, 0x7a),
    ("f12", "F12", 111, 0x7b),
    ("f13", "F13", 105, 0x7c),
    ("f14", "F14", 107, 0x7d),
    ("f15", "F15", 113, 0x7e),
    ("f16", "F16", 106, 0x7f),
    ("f17", "F17", 64, 0x80),
    ("f18", "F18", 79, 0x81),
    ("f19", "F19", 80, 0x82),
    ("f20", "F20", 90, 0x83),
];

#[derive(Clone, Debug, PartialEq)]
struct Key {
    ctrl: bool,
    alt: bool,
    shift: bool,
    /// The Windows key there
    cmd: bool,
    name: String,
}

impl Key {
    fn parse(text: &str) -> Option<Self> {
        let mut key = Self { ctrl: false, alt: false, shift: false, cmd: false, name: String::new() };
        let mut rest = text;
        // the last one can be a minus itself
        while let Some((first, after)) = rest.split_once('-').filter(|(f, a)| !f.is_empty() && !a.is_empty()) {
            match first {
                "ctrl" => key.ctrl = true,
                "alt" => key.alt = true,
                "shift" => key.shift = true,
                "cmd" => key.cmd = true,
                _ => return None,
            }
            rest = after;
        }
        key.name = rest.to_owned();
        key.is_known().then_some(key)
    }
    fn is_known(&self) -> bool {
        let mut chars = self.name.chars();
        let one =
            matches!((chars.next(), chars.next()), (Some(c), None) if c.is_alphanumeric() || c.is_ascii_punctuation());
        one || NAMED.iter().any(|n| n.0 == self.name)
    }
    /// Alone, a letter couldn't be typed any more. Function keys are free for this.
    fn is_usable(&self) -> bool {
        let function = self.name.len() > 1 && self.name.starts_with('f');
        self.is_known() && (self.ctrl || self.alt || self.cmd || function)
    }
    fn write(&self) -> String {
        let parts = [(self.ctrl, "ctrl-"), (self.alt, "alt-"), (self.shift, "shift-"), (self.cmd, "cmd-")];
        let parts: String = parts.into_iter().filter(|(on, _)| *on).map(|(_, part)| part).collect();
        parts + &self.name
    }
}

/// As it's written in the setup. None if it can't be used for this.
pub fn of(keystroke: &Keystroke) -> Option<String> {
    let m = &keystroke.modifiers;
    let name = keystroke.key.to_lowercase();
    let key = Key { ctrl: m.control, alt: m.alt, shift: m.shift, cmd: m.platform, name };
    key.is_usable().then(|| key.write())
}

/// For people
pub fn text(key: &str) -> String {
    let Some(key) = Key::parse(key) else { return key.into() };
    let named = NAMED.iter().find(|n| n.0 == key.name).map(|n| n.1.to_owned());
    let name = named.unwrap_or_else(|| key.name.to_uppercase());
    let signs =
        if cfg!(target_os = "macos") { ["⌃", "⌥", "⇧", "⌘"] } else { ["Ctrl+", "Alt+", "Shift+", "Win+"] };
    let parts = [key.ctrl, key.alt, key.shift, key.cmd].into_iter().zip(signs);
    parts.filter(|(on, _)| *on).map(|(_, sign)| sign).collect::<String>() + &name
}

#[cfg(any(test, feature = "pictures"))]
pub use pretended::Hotkeys;
#[cfg(not(any(test, feature = "pictures")))]
pub use system::Hotkeys;

/// Tests and pictures don't take keys from the computer.
#[cfg(any(test, feature = "pictures"))]
mod pretended {
    pub struct Hotkeys(Vec<String>);

    impl Hotkeys {
        pub fn new(_: impl Fn(&str, bool) + Send + 'static) -> Self {
            Self(vec![])
        }
        pub fn set(&mut self, keys: Vec<String>) {
            self.0 = keys;
        }
        /// Whether a key can't be had. One seems to be taken.
        pub fn is_taken(&self, key: &str) -> bool {
            key == "ctrl-alt-2" && self.0.iter().any(|k| k == key)
        }
    }
}

#[cfg(target_os = "macos")]
#[cfg_attr(any(test, feature = "pictures"), allow(dead_code))]
mod system {
    use super::{Key, NAMED};
    use objc2_foundation::NSData;
    use std::ffi::c_void;
    use std::ptr::null_mut;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Id {
        signature: u32,
        id: u32,
    }
    #[repr(C)]
    struct Kind {
        class: u32,
        kind: u32,
    }
    type Handler = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        static kTISPropertyUnicodeKeyLayoutData: *const c_void;
        fn GetEventDispatcherTarget() -> *mut c_void;
        fn InstallEventHandler(
            target: *mut c_void,
            handler: Handler,
            count: usize,
            kinds: *const Kind,
            context: *mut c_void,
            out: *mut *mut c_void,
        ) -> i32;
        fn RemoveEventHandler(handler: *mut c_void) -> i32;
        fn GetEventKind(event: *mut c_void) -> u32;
        fn GetEventParameter(
            event: *mut c_void,
            name: u32,
            kind: u32,
            actual: *mut u32,
            size: usize,
            actual_size: *mut usize,
            out: *mut c_void,
        ) -> i32;
        fn RegisterEventHotKey(
            code: u32,
            modifiers: u32,
            id: Id,
            target: *mut c_void,
            options: u32,
            out: *mut *mut c_void,
        ) -> i32;
        fn UnregisterEventHotKey(key: *mut c_void) -> i32;
        fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *mut c_void;
        fn TISGetInputSourceProperty(source: *mut c_void, name: *const c_void) -> *const c_void;
        fn LMGetKbdType() -> u8;
        fn UCKeyTranslate(
            layout: *const c_void,
            code: u16,
            action: u16,
            modifiers: u32,
            keyboard: u32,
            options: u32,
            dead: *mut u32,
            most: usize,
            length: *mut usize,
            text: *mut u16,
        ) -> i32;
        fn CFRelease(object: *const c_void);
    }

    const fn code(name: [u8; 4]) -> u32 {
        u32::from_be_bytes(name)
    }
    const PRESSED: u32 = 5;
    const RELEASED: u32 = 6;
    /// Where the digits are, from 0: on some keyboards they need Shift to be typed
    const DIGITS: [u32; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];

    type Pressed = Box<dyn Fn(&str, bool)>;
    struct Context {
        keys: Vec<(String, *mut c_void)>,
        pressed: Pressed,
    }
    /// To be used only on the main thread, where the events come too
    pub struct Hotkeys {
        context: *mut Context,
        handler: *mut c_void,
        taken: Vec<String>,
    }

    unsafe extern "C" fn handle(_: *mut c_void, event: *mut c_void, context: *mut c_void) -> i32 {
        let mut id = Id::default();
        // SAFETY: the context lives as long as the handler, and nobody changes it during an event, as both are on the
        // main thread. The key is looked up before it's used, as what it does may change the keys.
        unsafe {
            let (name, kind) = (code(*b"----"), code(*b"hkid"));
            let out = (&raw mut id).cast();
            if GetEventParameter(event, name, kind, null_mut(), size_of::<Id>(), null_mut(), out) == 0 {
                let context = context.cast::<Context>();
                let keys = &(*context).keys;
                let key = keys.get(id.id as usize).map(|(key, _)| key.clone());
                if let Some(key) = key {
                    ((*context).pressed)(&key, GetEventKind(event) == PRESSED);
                }
            }
        }
        0
    }

    /// The key that types a character, on the keyboard as it's set now, and whether that's with Shift
    fn find(character: char) -> Option<(u32, bool)> {
        if let Some(digit) = character.to_digit(10) {
            return Some((DIGITS[digit as usize], false));
        }
        // SAFETY: the layout's data belongs to the source, which is released after the last use
        unsafe {
            let source = TISCopyCurrentASCIICapableKeyboardLayoutInputSource();
            if source.is_null() {
                return None;
            }
            let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData).cast::<NSData>();
            let found = data.as_ref().and_then(|data| {
                let layout = data.to_vec();
                let keys = [0, 2].into_iter().flat_map(|shift| (0..128u16).map(move |key| (key, shift)));
                keys.into_iter().find(|(key, shift)| {
                    let (mut dead, mut length, mut text) = (0, 0, [0u16; 4]);
                    let keyboard = u32::from(LMGetKbdType());
                    let (layout, text_out) = (layout.as_ptr().cast(), text.as_mut_ptr());
                    // as it's shown on the key, without waiting for the letter an accent belongs to
                    UCKeyTranslate(layout, *key, 3, *shift, keyboard, 1, &mut dead, 4, &mut length, text_out);
                    String::from_utf16_lossy(&text[..length.min(4)]).chars().eq([character])
                })
            });
            CFRelease(source);
            found.map(|(key, shift)| (key.into(), shift != 0))
        }
    }

    impl Hotkeys {
        pub fn new(pressed: impl Fn(&str, bool) + Send + 'static) -> Self {
            let context = Box::into_raw(Box::new(Context { keys: vec![], pressed: Box::new(pressed) }));
            let class = code(*b"keyb");
            let kinds = [Kind { class, kind: PRESSED }, Kind { class, kind: RELEASED }];
            let mut handler = null_mut();
            // SAFETY: the context is freed only after the handler is gone
            unsafe {
                let target = GetEventDispatcherTarget();
                InstallEventHandler(target, handle, 2, kinds.as_ptr(), context.cast(), &mut handler);
            }
            Self { context, handler, taken: vec![] }
        }
        pub fn set(&mut self, keys: Vec<String>) {
            // SAFETY: on the main thread, no event is being handled by now, or it doesn't use the keys any more
            let now = unsafe { &mut (*self.context).keys };
            for (_, key) in now.drain(..).filter(|(_, key)| !key.is_null()) {
                // SAFETY: it's registered
                unsafe { UnregisterEventHotKey(key) };
            }
            self.taken.clear();
            for text in keys {
                let (mut key, id) = (null_mut(), Id { signature: code(*b"Bmix"), id: now.len() as u32 });
                let known = Key::parse(&text).and_then(|k| {
                    let named = NAMED.iter().find(|n| n.0 == k.name).map(|n| (n.2, false));
                    Some((named.or_else(|| find(k.name.chars().next()?))?, k))
                });
                if let Some(((code, shift), k)) = known {
                    let parts = [(k.cmd, 0x100), (k.shift || shift, 0x200), (k.alt, 0x800), (k.ctrl, 0x1000)];
                    let modifiers = parts.iter().filter(|(on, _)| *on).map(|(_, bit)| bit).sum();
                    // SAFETY: it only writes the key
                    unsafe { RegisterEventHotKey(code, modifiers, id, GetEventDispatcherTarget(), 0, &mut key) };
                }
                if key.is_null() {
                    self.taken.push(text.clone());
                }
                now.push((text, key));
            }
        }
        /// Whether a key can't be had. The Mac doesn't always say so if another application has it.
        pub fn is_taken(&self, key: &str) -> bool {
            self.taken.iter().any(|k| k == key)
        }
    }
    impl Drop for Hotkeys {
        fn drop(&mut self) {
            self.set(vec![]);
            // SAFETY: nothing uses them after this
            unsafe {
                if !self.handler.is_null() {
                    RemoveEventHandler(self.handler);
                }
                drop(Box::from_raw(self.context));
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::ptr::null;
        use std::sync::mpsc::channel;

        unsafe extern "C" {
            fn CreateEvent(
                allocator: *const c_void,
                class: u32,
                kind: u32,
                when: f64,
                attributes: u32,
                out: *mut *mut c_void,
            ) -> i32;
            fn SetEventParameter(event: *mut c_void, name: u32, kind: u32, size: usize, data: *const c_void) -> i32;
            fn SendEventToEventTarget(event: *mut c_void, target: *mut c_void) -> i32;
            fn ReleaseEvent(event: *mut c_void);
        }

        #[test]
        #[ignore = "takes two keys from the system for a moment"]
        fn keys_are_taken_and_heard() {
            let (said, heard) = channel();
            let mut hotkeys = Hotkeys::new(move |key, down| said.send((key.to_owned(), down)).unwrap());
            let keys = ["ctrl-alt-shift-cmd-f19", "ctrl-alt-shift-cmd-k"];
            hotkeys.set([&keys[..], &["ctrl-alt-shift-cmd-ж"]].concat().iter().map(|k| k.to_string()).collect());
            assert!(keys.iter().all(|k| !hotkeys.is_taken(k)));
            assert!(hotkeys.is_taken("ctrl-alt-shift-cmd-ж"), "no key types that");
            // as the system would say it, but only to this program
            let press = |id: u32, kind: u32| unsafe {
                let (mut event, id) = (null_mut(), Id { signature: code(*b"Bmix"), id });
                assert_eq!(CreateEvent(null(), code(*b"keyb"), kind, 0.0, 0, &mut event), 0);
                let (name, of) = (code(*b"----"), code(*b"hkid"));
                assert_eq!(SetEventParameter(event, name, of, size_of::<Id>(), (&raw const id).cast()), 0);
                SendEventToEventTarget(event, GetEventDispatcherTarget());
                ReleaseEvent(event);
            };
            press(1, PRESSED);
            press(1, RELEASED);
            press(0, PRESSED);
            let all: Vec<_> = heard.try_iter().collect();
            assert_eq!(all, [(keys[1].into(), true), (keys[1].into(), false), (keys[0].into(), true)]);
        }
    }
}

#[cfg(windows)]
#[cfg_attr(any(test, feature = "pictures"), allow(dead_code))]
mod system {
    use super::{Key, NAMED};
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, WM_HOTKEY};

    const LOOK: Duration = Duration::from_millis(10);

    /// The keys belong to a thread, which ends with this.
    pub struct Hotkeys {
        /// None as it ends
        keys: Option<Sender<Vec<String>>>,
        thread: Option<JoinHandle<()>>,
        taken: Arc<Mutex<Vec<String>>>,
    }

    fn register(id: i32, text: &str) -> Option<VIRTUAL_KEY> {
        let key = Key::parse(text)?;
        let mut shift = key.shift;
        let code = match NAMED.iter().find(|n| n.0 == key.name) {
            Some(named) => named.3 as u16,
            None => {
                let mut units = [0; 2];
                let unit = *key.name.chars().next()?.encode_utf16(&mut units).first()?;
                // SAFETY: it only looks at the keyboard's layout
                let found = unsafe { VkKeyScanW(unit) };
                if found == -1 {
                    return None;
                }
                shift |= found & 0x100 != 0;
                found as u16 & 0xff
            }
        };
        let parts = [(key.ctrl, MOD_CONTROL), (key.alt, MOD_ALT), (shift, MOD_SHIFT), (key.cmd, MOD_WIN)];
        let modifiers = parts.into_iter().filter(|(on, _)| *on).fold(MOD_NOREPEAT, |all, (_, part)| all | part);
        // SAFETY: without a window, its messages come to this thread
        unsafe { RegisterHotKey(None, id, modifiers, code.into()) }.ok()?;
        Some(VIRTUAL_KEY(code))
    }

    fn run(wanted: &Receiver<Vec<String>>, taken: &Mutex<Vec<String>>, pressed: &dyn Fn(&str, bool)) {
        let mut keys: Vec<(String, Option<VIRTUAL_KEY>, bool)> = vec![];
        loop {
            let new = if keys.is_empty() {
                wanted.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                wanted.recv_timeout(LOOK)
            };
            match new {
                Ok(new) => {
                    for (id, (key, code, held)) in keys.drain(..).enumerate() {
                        if code.is_some() {
                            // SAFETY: it was registered on this thread
                            let _ = unsafe { UnregisterHotKey(None, id as i32) };
                        }
                        if held {
                            pressed(&key, false);
                        }
                    }
                    let all = new.into_iter().enumerate();
                    keys = all.map(|(id, key)| (key.clone(), register(id as i32, &key), false)).collect();
                    let without = keys.iter().filter(|(_, code, _)| code.is_none());
                    let without = without.map(|(key, ..)| key.clone()).collect();
                    *taken.lock().unwrap_or_else(|e| e.into_inner()) = without;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let mut message = MSG::default();
            // SAFETY: a message of this thread's own
            while unsafe { PeekMessageW(&mut message, None, WM_HOTKEY, WM_HOTKEY, PM_REMOVE) }.as_bool() {
                if let Some((key, _, held)) = keys.get_mut(message.wParam.0) {
                    *held = true;
                    pressed(key, true);
                }
            }
            // Windows doesn't say when one is let go
            for (key, code, held) in keys.iter_mut().filter(|(_, _, held)| *held) {
                // SAFETY: it only looks at the keyboard
                if code.is_some_and(|c| unsafe { GetAsyncKeyState(c.0.into()) } >= 0) {
                    *held = false;
                    pressed(key, false);
                }
            }
        }
    }

    impl Hotkeys {
        pub fn new(pressed: impl Fn(&str, bool) + Send + 'static) -> Self {
            let (keys, wanted) = channel();
            let taken = Arc::new(Mutex::default());
            let without = taken.clone();
            // without the thread, keys do nothing
            let thread = std::thread::Builder::new().name("hotkeys".into());
            let thread = thread.spawn(move || run(&wanted, &without, &pressed)).ok();
            Self { keys: Some(keys), thread, taken }
        }
        pub fn set(&mut self, keys: Vec<String>) {
            let _ = self.keys.iter().try_for_each(|k| k.send(keys.clone()));
        }
        /// Whether a key can't be had, as another application has it
        pub fn is_taken(&self, key: &str) -> bool {
            self.taken.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|k| k == key)
        }
    }

    impl Drop for Hotkeys {
        fn drop(&mut self) {
            self.keys = None;
            // it may have the session at this moment
            let _ = self.thread.take().map(JoinHandle::join);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_written_and_read() {
        for key in ["ctrl-alt-m", "f13", "shift-cmd-space", "ctrl--", "alt-shift-è"] {
            assert_eq!(Key::parse(key).unwrap().write(), key);
        }
        for wrong in ["", "ctrl-", "hyper-m", "ctrl-wheel", "mm"] {
            assert_eq!(Key::parse(wrong), None, "{wrong}");
        }
        let of = |k: &'static str| super::of(&Keystroke::parse(k).unwrap());
        assert_eq!(of("ctrl-alt-m").as_deref(), Some("ctrl-alt-m"));
        assert_eq!(of("f13").as_deref(), Some("f13"));
        // these are for typing
        assert_eq!((of("m"), of("shift-m"), of("space")), (None, None, None));
        let shown = if cfg!(target_os = "macos") { "⌃⌥M" } else { "Ctrl+Alt+M" };
        assert_eq!(text("ctrl-alt-m"), shown);
    }
}

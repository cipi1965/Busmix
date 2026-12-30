//! New versions. On the Mac Sparkle looks for them, shows what's new and installs them. On Windows WinSparkle does,
//! except for looking by itself, as it then opens a window. They come with the app, and nothing here works without them.
//! From the design (FigCraft, "Settings and updates").

#[cfg(not(any(test, feature = "pictures")))]
pub use system::start;
#[cfg(all(windows, not(any(test, feature = "pictures"))))]
pub use system::stop;
pub use system::{check, set, state};

#[derive(Clone, PartialEq, Debug)]
pub struct State {
    /// Whether it looks by itself
    pub on: bool,
    /// When it last looked, as in "today at 9:12"
    pub checked: Option<String>,
    /// The new version
    pub found: Option<String>,
}

/// The version in a list of updates, which has only the newest
#[cfg(any(windows, test))]
fn listed(list: &str) -> Option<&str> {
    let version = list.split_once("<sparkle:version>")?.1.split_once("</sparkle:version>")?.0.trim();
    numbers(version).map(|_| version)
}
#[cfg(any(windows, test))]
fn numbers(version: &str) -> Option<Vec<u32>> {
    version.split('.').map(|n| n.parse().ok()).collect()
}
#[cfg(any(windows, test))]
fn newer(version: &str, than: &str) -> bool {
    numbers(version).is_some_and(|v| numbers(than).is_some_and(|t| v > t))
}
/// The key to which updates are signed, the same as on the Mac
#[cfg(any(windows, test))]
fn key() -> Option<&'static str> {
    let info = include_str!("../app/Info.plist").split_once("<key>SUPublicEDKey</key><string>")?.1;
    Some(info.split_once("</string>")?.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_tells_the_newest_version() {
        let list = "<item><title>Busmix 1.10.0</title> <sparkle:version>1.10.0</sparkle:version></item>";
        assert_eq!(listed(list), Some("1.10.0"));
        assert_eq!(listed("<html>Not found</html>"), None);
        assert_eq!(listed("<sparkle:version>new</sparkle:version>"), None);
        assert!(newer("1.10.0", "1.9.3") && newer("2.0.0", "1.9.3") && newer("1.9.4", "1.9.3"));
        assert!(!newer("1.9.3", "1.9.3") && !newer("1.8.12", "1.9.3") && !newer("", "1.9.3"));
        // 32 bytes in base64
        assert_eq!(key().map(str::len), Some(44));
    }
}

/// Neither tests nor pictures look for any.
#[cfg(any(test, feature = "pictures"))]
pub mod system {
    use super::State;
    use std::cell::RefCell;

    thread_local! {
        static NOW: RefCell<State> =
            RefCell::new(State { on: true, checked: Some("today at 9:12".into()), found: None });
    }

    pub fn state() -> Option<State> {
        Some(NOW.with_borrow(State::clone))
    }
    pub fn set(on: bool) {
        NOW.with_borrow_mut(|now| now.on = on);
    }
    pub fn check() {
        NOW.with_borrow_mut(|now| now.checked = Some("today at 9:13".into()));
    }
    pub fn pretend(found: Option<&str>) {
        NOW.with_borrow_mut(|now| now.found = found.map(Into::into));
    }
}

#[cfg(all(windows, not(any(test, feature = "pictures"))))]
mod system {
    use super::{State, key, listed, newer};
    use crate::tray;
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::ptr::null_mut;
    use std::sync::OnceLock;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, FILETIME, HMODULE, SYSTEMTIME};
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    use windows::core::{HSTRING, PCSTR, PCWSTR, w};

    const VERSION: &str = env!("CARGO_PKG_VERSION");
    const LIST: &str = "https://github.com/cipi1965/Busmix/releases/latest/download/appcast-windows.xml";
    const DAY: u64 = 24 * 60 * 60;

    /// Where WinSparkle keeps what it knows, and this too
    const PLACE: &CStr = c"Software\\Busmix\\Updates";
    /// WinSparkle's names
    const CHECKED: &str = "LastCheckTime";
    const SKIPPED: &str = "SkipThisVersion";
    /// Ours: "0" if it's not to look by itself, the version found, and another list, to try updates
    const BY_ITSELF: &str = "LookByItself";
    const FOUND: &str = "Found";
    const OTHER_LIST: &str = "List";

    struct WinSparkle {
        check: unsafe extern "C" fn(),
        cleanup: unsafe extern "C" fn(),
    }
    static WINSPARKLE: OnceLock<WinSparkle> = OnceLock::new();

    fn place() -> HSTRING {
        HSTRING::from(PLACE.to_str().unwrap())
    }
    fn read(name: &str) -> Option<String> {
        let mut text = [0u16; 512];
        let mut size = size_of_val(&text) as u32;
        // SAFETY: the size is that of the buffer
        let there = unsafe {
            let to = Some(text.as_mut_ptr().cast());
            RegGetValueW(HKEY_CURRENT_USER, &place(), &HSTRING::from(name), RRF_RT_REG_SZ, None, to, Some(&mut size))
        };
        let text = String::from_utf16_lossy(&text[..(size as usize / 2).min(text.len())]);
        there.is_ok().then(|| text.trim_end_matches('\0').to_owned())
    }
    /// Without a value it's deleted.
    fn write(name: &str, value: Option<&str>) {
        let name = HSTRING::from(name);
        // SAFETY: the size is that of the text, with the 0 at its end
        let done = unsafe {
            match value.map(HSTRING::from) {
                Some(value) => {
                    let size = (value.len() as u32 + 1) * 2;
                    let from = Some(value.as_ptr().cast());
                    RegSetKeyValueW(HKEY_CURRENT_USER, &place(), &name, REG_SZ.0, from, size)
                }
                None => RegDeleteKeyValueW(HKEY_CURRENT_USER, &place(), &name),
            }
        };
        if done != ERROR_FILE_NOT_FOUND
            && let Err(e) = done.ok()
        {
            eprintln!("busmix-ui: updates: {}", e.message());
        }
    }

    /// # Safety
    /// `F` has to be the type of that function.
    unsafe fn function<F: Copy>(library: HMODULE, name: &CStr) -> Result<F, String> {
        // SAFETY: the name ends with 0
        let f = unsafe { GetProcAddress(library, PCSTR(name.as_ptr().cast())) };
        let f = f.ok_or_else(|| format!("WinSparkle has no {}", name.to_string_lossy()))?;
        // SAFETY: both are pointers to functions
        Ok(unsafe { std::mem::transmute_copy(&f) })
    }

    // WinSparkle calls these from its own threads
    unsafe extern "C" fn found() {
        std::thread::spawn(look);
    }
    unsafe extern "C" fn not_found() {
        write(FOUND, None);
    }
    /// The installer has started, and waits for the end of this one.
    unsafe extern "C" fn installing() {
        tray::quit_running();
    }

    fn load() -> Result<WinSparkle, String> {
        type Text = unsafe extern "C" fn(*const c_char);
        type Callback = unsafe extern "C" fn(unsafe extern "C" fn());
        let file = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("WinSparkle.dll");
        let key = CString::new(key().ok_or("there's no key")?).unwrap();
        let list = CString::new(list()).map_err(|e| e.to_string())?;
        let [name, version] = ["Busmix", VERSION].map(HSTRING::from);
        // SAFETY: as declared in winsparkle.h, which wants all of this before init. It copies the texts.
        unsafe {
            let library = LoadLibraryExW(&HSTRING::from(file.as_path()), None, LOAD_WITH_ALTERED_SEARCH_PATH);
            let library = library.map_err(|e| format!("WinSparkle.dll: {}", e.message()))?;
            function::<Text>(library, c"win_sparkle_set_registry_path")?(PLACE.as_ptr());
            let details: unsafe extern "C" fn(PCWSTR, PCWSTR, PCWSTR) =
                function(library, c"win_sparkle_set_app_details")?;
            details(PCWSTR(name.as_ptr()), PCWSTR(name.as_ptr()), PCWSTR(version.as_ptr()));
            function::<Text>(library, c"win_sparkle_set_lang")?(c"en".as_ptr());
            function::<Text>(library, c"win_sparkle_set_appcast_url")?(list.as_ptr());
            // without a key it would take any update
            let set_key: unsafe extern "C" fn(*const c_char) -> c_int =
                function(library, c"win_sparkle_set_eddsa_public_key")?;
            if set_key(key.as_ptr()) != 1 {
                return Err("WinSparkle doesn't take the key".into());
            }
            // it would open a window with what it finds, and someone may be recording
            function::<unsafe extern "C" fn(c_int)>(library, c"win_sparkle_set_automatic_check_for_updates")?(0);
            function::<Callback>(library, c"win_sparkle_set_did_find_update_callback")?(found);
            function::<Callback>(library, c"win_sparkle_set_did_not_find_update_callback")?(not_found);
            function::<Callback>(library, c"win_sparkle_set_shutdown_request_callback")?(installing);
            let loaded = WinSparkle {
                check: function(library, c"win_sparkle_check_update_with_ui")?,
                cleanup: function(library, c"win_sparkle_cleanup")?,
            };
            function::<unsafe extern "C" fn()>(library, c"win_sparkle_init")?();
            Ok(loaded)
        }
    }

    /// Starts looking for new versions once a day, unless that's off.
    pub fn start() {
        match load() {
            Ok(loaded) => drop(WINSPARKLE.set(loaded)),
            Err(e) => return eprintln!("busmix-ui: no updates: {e}"),
        }
        std::thread::spawn(|| {
            loop {
                let since = |last: u64| now().checked_sub(last);
                if on() && checked().and_then(since).is_none_or(|s| s >= DAY) {
                    look();
                }
                std::thread::sleep(Duration::from_secs(60 * 60));
            }
        });
    }
    /// Closes WinSparkle's window
    pub fn stop() {
        if let Some(loaded) = WINSPARKLE.get() {
            // SAFETY: as declared in winsparkle.h
            unsafe { (loaded.cleanup)() }
        }
    }

    fn list() -> String {
        read(OTHER_LIST).unwrap_or_else(|| LIST.into())
    }
    fn on() -> bool {
        read(BY_ITSELF).as_deref() != Some("0")
    }
    fn now() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }
    fn checked() -> Option<u64> {
        read(CHECKED)?.parse().ok()
    }

    /// Reads the list, and keeps what's in it. Its signature isn't checked here: WinSparkle checks that of the installer,
    /// and nothing else is done with what this finds.
    fn look() {
        match get(&list()) {
            Ok(text) => match listed(&text) {
                Some(version) => {
                    write(FOUND, newer(version, VERSION).then_some(version));
                    write(CHECKED, Some(&now().to_string()));
                }
                None => eprintln!("busmix-ui: updates: there's no version in the list"),
            },
            Err(e) => eprintln!("busmix-ui: updates: {e}"),
        }
    }

    struct Handle(*mut c_void);
    impl Handle {
        fn new(handle: *mut c_void) -> Result<Self, String> {
            if handle.is_null() { Err(windows::core::Error::from_win32().message()) } else { Ok(Self(handle)) }
        }
    }
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: it's open
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }

    fn get(address: &str) -> Result<String, String> {
        let (secure, rest) = match address.split_once("://") {
            Some(("https", rest)) => (true, rest),
            Some(("http", rest)) => (false, rest),
            _ => return Err(format!("{address} isn't an address")),
        };
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (host, port) = match host.split_once(':') {
            Some((host, port)) => (host, port.parse().map_err(|_| format!("{port} isn't a port"))?),
            None => (host, if secure { 443 } else { 80 }),
        };
        let agent = HSTRING::from(format!("Busmix/{VERSION}"));
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let explain = |e: windows::core::Error| e.message();
        // SAFETY: the handles are open, the texts end with 0, and the sizes are those of the buffers
        unsafe {
            let none = PCWSTR::null();
            let session = Handle::new(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, none, none, 0))?;
            let host = Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
            let path = HSTRING::from(format!("/{path}"));
            let request =
                Handle::new(WinHttpOpenRequest(host.0, w!("GET"), &path, none, none, std::ptr::null(), flags))?;
            WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(explain)?;
            WinHttpReceiveResponse(request.0, null_mut()).map_err(explain)?;
            let (mut status, mut size) = (0u32, size_of::<u32>() as u32);
            let what = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
            let to = Some((&raw mut status).cast());
            WinHttpQueryHeaders(request.0, what, none, to, &mut size, null_mut()).map_err(explain)?;
            if status != 200 {
                return Err(format!("{address}: {status}"));
            }
            let (mut all, mut part) = (vec![], [0u8; 4096]);
            loop {
                let mut n = 0;
                WinHttpReadData(request.0, part.as_mut_ptr().cast(), part.len() as u32, &mut n).map_err(explain)?;
                if n == 0 {
                    return String::from_utf8(all).map_err(|e| e.to_string());
                }
                all.extend(&part[..n as usize]);
                if all.len() > 1 << 20 {
                    return Err(format!("{address} is too long"));
                }
            }
        }
    }

    fn when(seconds: u64) -> Option<String> {
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        // from 1601, in units of 100 ns
        let local = |seconds: u64| {
            let units = (seconds + 11_644_473_600) * 10_000_000;
            let time = FILETIME { dwLowDateTime: units as u32, dwHighDateTime: (units >> 32) as u32 };
            let (mut world, mut here) = (SYSTEMTIME::default(), SYSTEMTIME::default());
            // SAFETY: all are ours
            unsafe {
                FileTimeToSystemTime(&time, &mut world).ok()?;
                SystemTimeToTzSpecificLocalTime(None, &world, &mut here).ok()?;
            }
            Some(here)
        };
        let day = |t: SYSTEMTIME| (t.wYear, t.wMonth, t.wDay);
        let then = local(seconds)?;
        // SAFETY: it only asks
        let today = unsafe { GetLocalTime() };
        let time = format!("{}:{:02}", then.wHour, then.wMinute);
        Some(if day(then) == day(today) {
            format!("today at {time}")
        } else if local(now().checked_sub(DAY)?).is_some_and(|y| day(y) == day(then)) {
            format!("yesterday at {time}")
        } else {
            format!("on {} {}", then.wDay, MONTHS.get(then.wMonth as usize - 1)?)
        })
    }

    pub fn state() -> Option<State> {
        WINSPARKLE.get()?;
        let found = read(FOUND).filter(|f| newer(f, VERSION) && read(SKIPPED).as_ref() != Some(f));
        Some(State { on: on(), checked: checked().and_then(when), found })
    }
    pub fn set(on: bool) {
        write(BY_ITSELF, Some(if on { "1" } else { "0" }));
    }
    /// Shows the new version, or looks for one and says what it found.
    pub fn check() {
        if let Some(loaded) = WINSPARKLE.get() {
            // SAFETY: as declared in winsparkle.h. It has its own thread for its window.
            unsafe { (loaded.check)() }
        }
    }
}

#[cfg(all(target_os = "macos", not(any(test, feature = "pictures"))))]
mod system {
    use super::State;
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_foundation::{NSBundle, NSCalendar, NSDate, NSDateFormatter, NSError, NSLocale, NSString, ns_string};
    use std::cell::{OnceCell, RefCell};

    /// SPUUserUpdateChoice
    const SKIP: isize = 0;

    define_class!(
        // SAFETY: NSObject has no rules for subclasses, and there's no Drop. The methods are as declared in
        // SPUUpdaterDelegate.h and SPUStandardUserDriverDelegate.h, whose protocols are known only with the framework.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "BusmixUpdates"]
        #[ivars = RefCell<Option<String>>]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        impl Delegate {
            #[unsafe(method(updater:didFindValidUpdate:))]
            fn found(&self, _: &AnyObject, update: &AnyObject) {
                // SAFETY: as declared in SUAppcastItem.h
                let version: Retained<NSString> = unsafe { msg_send![update, displayVersionString] };
                self.ivars().replace(Some(version.to_string()));
            }
            #[unsafe(method(updaterDidNotFindUpdate:))]
            fn not_found(&self, _: &AnyObject) {
                self.ivars().take();
            }
            #[unsafe(method(updater:userDidMakeChoice:forUpdate:state:))]
            fn chosen(&self, _: &AnyObject, choice: isize, _: &AnyObject, _: &AnyObject) {
                if choice == SKIP {
                    self.ivars().take();
                }
            }
            #[unsafe(method(supportsGentleScheduledUpdateReminders))]
            fn shows_found(&self) -> bool {
                true
            }
            /// Someone may be recording: what it finds by itself is only told in Busmix's window and menu.
            #[unsafe(method(standardUserDriverShouldHandleShowingScheduledUpdate:andInImmediateFocus:))]
            fn opens_by_itself(&self, _: &AnyObject, _: bool) -> bool {
                false
            }
            /// Sparkle wants this too from who shows it. `found` was called before.
            #[unsafe(method(standardUserDriverWillHandleShowingUpdate:forUpdate:state:))]
            fn is_shown(&self, _: bool, _: &AnyObject, _: &AnyObject) {}
        }
    );

    struct Updater {
        controller: Retained<AnyObject>,
        updater: Retained<AnyObject>,
        /// Sparkle doesn't hold it
        delegate: Retained<Delegate>,
    }

    thread_local! {
        /// On the main thread, if the app has Sparkle
        static UPDATER: OnceCell<Updater> = const { OnceCell::new() };
    }

    fn load() -> Result<Updater, String> {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        let folder = NSBundle::mainBundle().privateFrameworksPath().ok_or("not in an app")?;
        let bundle = NSBundle::bundleWithPath(&NSString::from_str(&format!("{folder}/Sparkle.framework")));
        // SAFETY: it's Sparkle, which does nothing before it's started
        if !bundle.is_some_and(|b| unsafe { b.load() }) {
            return Err("this app is without Sparkle".into());
        }
        let class = AnyClass::get(c"SPUStandardUpdaterController").ok_or("Sparkle is another version")?;
        let delegate = Delegate::alloc(mtm).set_ivars(RefCell::default());
        // SAFETY: NSObject's init; the others as declared in SPUStandardUpdaterController.h and SPUUpdater.h
        unsafe {
            let delegate: Retained<Delegate> = msg_send![super(delegate), init];
            let controller: Allocated<AnyObject> = msg_send![class, alloc];
            let controller: Option<Retained<AnyObject>> = msg_send![
                controller,
                initWithStartingUpdater: false,
                updaterDelegate: &*delegate,
                userDriverDelegate: &*delegate,
            ];
            let controller = controller.ok_or("Sparkle doesn't start")?;
            let updater: Retained<AnyObject> = msg_send![&*controller, updater];
            let started: Result<(), Retained<NSError>> = msg_send![&*updater, startUpdater: _];
            started.map_err(|e| e.localizedDescription().to_string())?;
            Ok(Updater { controller, updater, delegate })
        }
    }

    /// Starts looking for new versions once a day, unless that's off.
    pub fn start() {
        match load() {
            Ok(updater) => UPDATER.with(|u| drop(u.set(updater))),
            Err(e) => eprintln!("busmix-ui: no updates: {e}"),
        }
    }

    fn with<T>(what: impl FnOnce(&Updater) -> T) -> Option<T> {
        UPDATER.with(|u| u.get().map(what))
    }

    fn when(date: &NSDate) -> String {
        let calendar = NSCalendar::currentCalendar();
        let format = if calendar.isDateInToday(date) {
            ns_string!("'today at' H:mm")
        } else if calendar.isDateInYesterday(date) {
            ns_string!("'yesterday at' H:mm")
        } else {
            ns_string!("'on' d MMMM")
        };
        let formatter = NSDateFormatter::new();
        // like all other texts of the window
        formatter.setLocale(Some(&NSLocale::localeWithLocaleIdentifier(ns_string!("en_US_POSIX"))));
        formatter.setDateFormat(Some(format));
        formatter.stringFromDate(date).to_string()
    }

    pub fn state() -> Option<State> {
        with(|u| {
            // SAFETY: as declared in SPUUpdater.h
            let (on, last): (bool, Option<Retained<NSDate>>) = unsafe {
                (msg_send![&*u.updater, automaticallyChecksForUpdates], msg_send![&*u.updater, lastUpdateCheckDate])
            };
            State { on, checked: last.map(|l| when(&l)), found: u.delegate.ivars().borrow().clone() }
        })
    }
    pub fn set(on: bool) {
        // SAFETY: as declared in SPUUpdater.h
        with(|u| -> () { unsafe { msg_send![&*u.updater, setAutomaticallyChecksForUpdates: on] } });
    }
    /// Shows the new version, or looks for one and says what it found.
    pub fn check() {
        // Later, from the run loop: it may show a dialog and wait for its end, and GPUI can't be called again until
        // whoever called this is done.
        // SAFETY: NSObject's method, with one that the controller has
        with(|u| unsafe {
            let none: Option<&AnyObject> = None;
            let _: () = msg_send![
                &*u.controller, performSelector: sel!(checkForUpdates:), withObject: none, afterDelay: 0f64
            ];
        });
    }
}

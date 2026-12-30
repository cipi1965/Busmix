//! New versions, on the Mac: Sparkle looks for them, shows what's new and installs them. It's in the app's bundle, and
//! nothing here works without it. From the design (FigCraft, "Settings and updates").

#[cfg(all(target_os = "macos", not(any(test, feature = "pictures"))))]
pub use system::start;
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
    use super::State;

    pub fn state() -> Option<State> {
        None
    }
    pub fn set(_: bool) {}
    pub fn check() {}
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

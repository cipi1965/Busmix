//! The icon in the Mac's menu bar and its menu, from the design (FigCraft, "Mac app"). It stays when the window is
//! closed. The menu is made anew each time it opens.
#![cfg(target_os = "macos")]

use crate::mixer::problems;
use busmix_io::Session;
use busmix_io::engine::{INPUTS, Level};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSImage, NSImageView, NSMenu, NSMenuDelegate, NSMenuItem,
    NSStatusBar, NSStatusItem,
};
use objc2_foundation::{
    NSActivityOptions, NSBundle, NSData, NSError, NSPoint, NSProcessInfo, NSRect, NSSize, NSString, ns_string,
};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

const ICON: &[u8] = include_bytes!("../app/menubar.svg");
const DOT: &[u8] =
    br##"<svg xmlns="http://www.w3.org/2000/svg" width="7" height="7"><circle cx="3.5" cy="3.5" r="3.5" fill="#e5484d"/></svg>"##;

struct Ivars {
    session: Arc<Session>,
    open: Box<dyn Fn()>,
    quit: Box<dyn Fn()>,
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and there's no Drop
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BusmixMenuBar"]
    #[ivars = Ivars]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSMenuDelegate for Target {
        #[unsafe(method(menuNeedsUpdate:))]
        fn needs_update(&self, menu: &NSMenu) {
            self.fill(menu);
        }
    }

    impl Target {
        #[unsafe(method(openBusmix:))]
        fn open(&self, _: Option<&AnyObject>) {
            (self.ivars().open)();
        }
        #[unsafe(method(quitBusmix:))]
        fn quit(&self, _: Option<&AnyObject>) {
            (self.ivars().quit)();
        }
        #[unsafe(method(mute:))]
        fn mute(&self, item: &NSMenuItem) {
            if let Ok(place) = usize::try_from(item.tag()) {
                self.level(place).mute.fetch_xor(true, Relaxed);
            }
        }
        #[unsafe(method(openAtLogin:))]
        fn open_at_login(&self, _: Option<&AnyObject>) {
            login::toggle();
        }
    }
);

impl Target {
    /// Inputs first, then buses
    fn level(&self, place: usize) -> &Level {
        let controls = self.ivars().session.controls();
        match place.checked_sub(INPUTS) {
            None => &controls.inputs[place].level,
            Some(bus) => &controls.buses[bus].level,
        }
    }

    fn fill(&self, menu: &NSMenu) {
        let mtm = self.mtm();
        menu.removeAllItems();
        let header = |text: &str| menu.addItem(&NSMenuItem::sectionHeaderWithTitle(&NSString::from_str(text), mtm));
        let line = || menu.addItem(&NSMenuItem::separatorItem(mtm));
        let item = |title: &str, action: Sel, on: bool, key: &str| {
            let (title, key) = (NSString::from_str(title), NSString::from_str(key));
            // SAFETY: the target has these actions
            let item = unsafe {
                let item =
                    NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &title, Some(action), &key);
                item.setTarget(Some(self));
                item
            };
            item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
            menu.addItem(&item);
            item
        };
        let mute = |place: usize, name: &str| {
            item(name, sel!(mute:), self.level(place).mute.load(Relaxed), "").setTag(place as isize);
        };

        let session = &self.ivars().session;
        problems(session).iter().for_each(|p| header(p));
        item("Open Busmix", sel!(openBusmix:), false, "");
        line();
        let layout = session.layout();
        if !layout.inputs.is_empty() {
            header("Muted inputs");
            layout.inputs.iter().for_each(|i| mute(i.index, &i.name));
        }
        if !layout.buses.is_empty() {
            header("Muted buses");
            layout.buses.iter().for_each(|b| mute(INPUTS + b.index, &b.name));
        }
        line();
        if let Some(on) = login::is_on() {
            item("Open at login", sel!(openAtLogin:), on, "");
        }
        item("Quit and stop mixing", sel!(quitBusmix:), false, "q");
    }
}

pub struct MenuBar {
    item: Retained<NSStatusItem>,
    dot: Retained<NSImageView>,
    target: Retained<Target>,
    /// Keeps the system from slowing the mixer down when it has no window
    _activity: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

fn image(svg: &[u8], size: f64) -> Option<Retained<NSImage>> {
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(svg))?;
    image.setSize(NSSize::new(size, size));
    Some(image)
}

impl MenuBar {
    /// `open` and `quit` are called while the menu closes, so what they do has to come later.
    pub fn new(session: Arc<Session>, open: impl Fn() + 'static, quit: impl Fn() + 'static) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let target = Target::alloc(mtm).set_ivars(Ivars { session, open: Box::new(open), quit: Box::new(quit) });
        // SAFETY: NSObject's init
        let target: Retained<Target> = unsafe { msg_send![super(target), init] };
        // -2 is NSSquareStatusItemLength
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(-2.0);
        let button = item.button(mtm)?;
        let icon = image(ICON, 18.0)?;
        // drawn in the menu bar's own colour
        icon.setTemplate(true);
        icon.setAccessibilityDescription(Some(ns_string!("Busmix")));
        button.setImage(Some(&icon));
        let dot = NSImageView::imageViewWithImage(&*image(DOT, 7.0)?, mtm);
        let bounds = button.bounds();
        let top = if button.isFlipped() { bounds.size.height / 2.0 - 10.0 } else { bounds.size.height / 2.0 + 3.0 };
        dot.setFrame(NSRect::new(NSPoint::new(bounds.size.width / 2.0 + 4.0, top), NSSize::new(7.0, 7.0)));
        dot.setHidden(true);
        button.addSubview(&dot);
        let menu = NSMenu::new(mtm);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        item.setMenu(Some(&menu));
        let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiatedAllowingIdleSystemSleep | NSActivityOptions::LatencyCritical,
            ns_string!("Mixing audio"),
        );
        Some(Self { item, dot, target, _activity: activity })
    }

    /// Shows whether something is wrong.
    pub fn update(&self) {
        let wrong = !problems(&self.target.ivars().session).is_empty();
        if self.dot.isHidden() == wrong {
            self.dot.setHidden(!wrong);
        }
    }
}

impl Drop for MenuBar {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

/// Opening with the computer. Only an app in a bundle can.
pub mod login {
    use super::*;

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
    fn status(service: &AnyObject) -> isize {
        // SAFETY: as above
        unsafe { msg_send![service, status] }
    }

    pub fn is_on() -> Option<bool> {
        service().map(|s| status(&s) == ENABLED)
    }

    pub fn toggle() {
        let Some(service) = service() else { return };
        // SAFETY: as above
        let result: Result<(), Retained<NSError>> = unsafe {
            if status(&service) == ENABLED {
                msg_send![&*service, unregisterAndReturnError: _]
            } else {
                msg_send![&*service, registerAndReturnError: _]
            }
        };
        if let Err(e) = result {
            eprintln!("busmix-ui: opening at login: {}", e.localizedDescription());
        }
        // the user turned it off in the settings, so it can only be turned on there
        if status(&service) == NEEDS_APPROVAL
            && let Some(class) = AnyClass::get(c"SMAppService")
        {
            // SAFETY: as above
            let _: () = unsafe { msg_send![class, openSystemSettingsLoginItems] };
        }
    }

    /// Whether the system started the app at login. Only known while it starts.
    pub fn started_it() -> bool {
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
}

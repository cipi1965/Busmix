use super::{Content, Size, work};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSView, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CFRunLoop, kCFRunLoopCommonModes};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use std::ffi::c_void;
use std::rc::Rc;

pub fn main_thread() -> MainThreadMarker {
    MainThreadMarker::new().expect("plugins are only used in the main thread")
}

pub fn prepare() {
    // no place in the Dock
    NSApplication::sharedApplication(main_thread()).setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}

pub fn run() {
    NSApplication::sharedApplication(main_thread()).run();
}

/// Not through the main dispatch queue: plugins wait for that in what they do here.
pub fn wake() {
    let Some(main) = CFRunLoop::main() else { return };
    let mode = unsafe { kCFRunLoopCommonModes }.map(|m| m.as_ref());
    unsafe { main.perform_block(mode, Some(&RcBlock::new(work))) };
    main.wake_up();
}

struct Inside {
    key: u64,
    content: Rc<dyn Content>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Inside]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _: &NSNotification) {
            crate::host::closed(self.ivars().key);
        }
        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _: &NSNotification) {
            crate::guard::window(self.ivars().key);
        }
        #[unsafe(method(windowWillResize:toSize:))]
        fn will_resize(&self, window: &NSWindow, size: NSSize) -> NSSize {
            let frame = NSRect::new(NSPoint::ZERO, size);
            let inner = window.contentRectForFrameRect(frame).size;
            let fit = self.ivars().content.fit(Size { width: inner.width, height: inner.height });
            window.frameRectForContentRect(NSRect::new(NSPoint::ZERO, NSSize::new(fit.width, fit.height))).size
        }
        #[unsafe(method(windowDidResize:))]
        fn did_resize(&self, notification: &NSNotification) {
            let window = notification.object().and_then(|o| o.downcast::<NSWindow>().ok());
            if let Some(size) = window.and_then(|w| w.contentView()).map(|v| v.frame().size) {
                self.ivars().content.resized(Size { width: size.width, height: size.height });
            }
        }
    }
);

pub struct Window {
    window: Retained<NSWindow>,
    _delegate: Retained<Delegate>,
}

impl Window {
    /// Not shown yet
    pub fn new(key: u64, title: &str, size: Size, resizable: bool, content: Rc<dyn Content>) -> Self {
        let main = main_thread();
        let mut style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable;
        if resizable {
            style |= NSWindowStyleMask::Resizable;
        }
        let rect = NSRect::new(NSPoint::ZERO, NSSize::new(size.width, size.height));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(main),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        let delegate = Delegate::alloc(main).set_ivars(Inside { key, content });
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(title));
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        Self { window, _delegate: delegate }
    }
    /// What a VST3 plugin is attached to
    pub fn parent(&self) -> *mut c_void {
        let view: Option<Retained<NSView>> = self.window.contentView();
        view.map_or(std::ptr::null_mut(), |v| Retained::as_ptr(&v) as *mut c_void)
    }
    pub fn scale(&self) -> f64 {
        1.0
    }
    /// The first time in the middle of the screen
    pub fn show(&self) {
        if !self.window.isVisible() && !self.window.isMiniaturized() {
            self.window.center();
        }
        self.window.makeKeyAndOrderFront(None);
        // the mixer is the application that's in front
        self.window.orderFrontRegardless();
        NSApplication::sharedApplication(main_thread()).activate();
    }
    pub fn set_title(&self, title: &str) {
        self.window.setTitle(&NSString::from_str(title));
    }
    pub fn resize(&self, size: Size) {
        // it grows downwards
        let frame = self.window.frame();
        let inner = NSRect::new(NSPoint::ZERO, NSSize::new(size.width, size.height));
        let new = self.window.frameRectForContentRect(inner).size;
        let top = NSPoint::new(frame.origin.x, frame.origin.y + frame.size.height - new.height);
        self.window.setFrame_display(NSRect::new(top, new), true);
    }
    pub fn window(&self) -> &NSWindow {
        &self.window
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.window.setDelegate(None);
        self.window.close();
    }
}

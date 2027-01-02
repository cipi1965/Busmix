//! What the plug-in asks of Core Audio: telling everyone about changes, and keeping the list of cables.

use crate::objects::{self, Changes, Setup};
use objc2_core_audio::*;
use objc2_core_foundation::{CFRetained, CFString, CFType};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicI32, AtomicPtr, Ordering::*};
use std::sync::{Mutex, mpsc};

/// `AudioServerPlugInHostInterface`
#[repr(C)]
pub struct Host {
    pub properties_changed: unsafe extern "C" fn(*const Host, u32, u32, *const AudioObjectPropertyAddress) -> i32,
    /// The caller releases what it gets
    pub copy_from_storage: unsafe extern "C" fn(*const Host, *const CFString, *mut *const CFType) -> i32,
    pub write_to_storage: unsafe extern "C" fn(*const Host, *const CFString, *const CFType) -> i32,
    pub delete_from_storage: unsafe extern "C" fn(*const Host, *const CFString) -> i32,
    pub request_configuration_change: unsafe extern "C" fn(*const Host, u32, u64, *mut std::ffi::c_void) -> i32,
}

static HOST: AtomicPtr<Host> = AtomicPtr::new(std::ptr::null_mut());
const KEY: &str = "cables";

/// Remembers Core Audio's interface and brings back the cables of the last time.
///
/// # Safety
/// `host` must be null or stay valid.
pub unsafe fn start(host: *const Host) {
    HOST.store(host.cast_mut(), Release);
    let Some(interface) = (unsafe { host.as_ref() }) else { return };
    let mut stored = std::ptr::null();
    let key = CFString::from_str(KEY);
    if unsafe { (interface.copy_from_storage)(host, &*key, &mut stored) } != 0 {
        return;
    }
    let Some(stored) = NonNull::new(stored.cast_mut()) else { return };
    let stored = unsafe { CFRetained::from_raw(stored) };
    let text = stored.downcast_ref::<CFString>().map(|t| t.to_string());
    if let Some(setup) = text.and_then(|t| objects::parse(&t)) {
        objects::set(setup);
    }
}

enum News {
    /// Changes of the list, and what to store after them
    List(Changes, String),
    /// A control, and which of its properties changed
    Control(AudioObjectID, &'static [u32]),
}
static NEWS: Mutex<Option<mpsc::Sender<News>>> = Mutex::new(None);

pub fn set(setup: Setup) {
    let mut news = NEWS.lock().unwrap_or_else(|e| e.into_inner());
    let changes = objects::set(setup);
    if changes != Changes::default() {
        send(&mut news, News::List(changes, objects::lasting_text()));
    }
}
pub fn control_changed(control: AudioObjectID, what: &'static [u32]) {
    if !what.is_empty() {
        send(&mut NEWS.lock().unwrap_or_else(|e| e.into_inner()), News::Control(control, what));
    }
}

fn send(news: &mut Option<mpsc::Sender<News>>, new: News) {
    // Core Audio may be holding a lock while it sets a property, and telling it may need the same one. One thread
    // does it all, so that what's stored last is what was set last.
    let news = news.get_or_insert_with(|| {
        let (news, all) = mpsc::channel();
        std::thread::spawn(move || all.iter().for_each(tell));
        news
    });
    let _ = news.send(new);
}

/// The program that wants the shared microphone, or to follow a volume. When that ends, others would hear silence from
/// the one, and nobody would hear what they play to the other.
static OWNER: AtomicI32 = AtomicI32::new(0);

pub fn set_owner(pid: i32) {
    OWNER.store(pid, Release);
}
/// Core Audio no longer knows a program, which is so when it ends.
pub fn ended(pid: i32) {
    if pid != 0
        && OWNER.load(Acquire) == pid
        && let Some(rest) = objects::unshared()
    {
        set(rest);
    }
}

fn tell(news: News) {
    let host = HOST.load(Acquire).cast_const();
    let Some(interface) = (unsafe { host.as_ref() }) else { return };
    let changed = |object: u32, selectors: &[u32]| {
        let address = |s: &u32| AudioObjectPropertyAddress {
            mSelector: *s,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        };
        let addresses: Vec<_> = selectors.iter().map(address).collect();
        unsafe { (interface.properties_changed)(host, object, addresses.len() as u32, addresses.as_ptr()) };
    };
    let (changes, list) = match news {
        News::List(changes, list) => (changes, list),
        News::Control(control, what) => return changed(control, what),
    };
    if changes.devices {
        changed(objects::PLUG_IN, &[kAudioPlugInPropertyDeviceList, kAudioObjectPropertyOwnedObjects]);
    }
    for id in changes.renamed {
        changed(id, &[kAudioObjectPropertyName]);
    }
    for id in changes.volumes {
        changed(id, &[kAudioObjectPropertyControlList, kAudioObjectPropertyOwnedObjects]);
    }
    changed(objects::PLUG_IN, &[objects::LIST]);
    let (key, text) = (CFString::from_str(KEY), CFString::from_str(&list));
    unsafe { (interface.write_to_storage)(host, &*key, (&raw const *text).cast()) };
    for (id, rate) in changes.rates {
        // it stops the device, calls `perform_configuration_change` and starts it again
        unsafe { (interface.request_configuration_change)(host, id, rate as u64, std::ptr::null_mut()) };
    }
}

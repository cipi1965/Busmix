//! Sends what applications play to the virtual outputs of their inputs, so that they're heard only through the mixer.
//!
//! This is what Windows' own volume mixer does when an output is chosen there for an application. Microsoft doesn't
//! document it. Windows remembers it by the program's file. Without the device, the application plays to the default one.
//!
//! Windows mixes the applications of an input, so it also has to set how loud each one is.

use super::virtual_usb;
use super::{apps, com, wasapi};
use crate::{Cable, Routed, files};
use busmix_engine::{Controls, Level};
use std::collections::{BTreeMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{ERole, eCommunications, eConsole, eMultimedia, eRender};
use windows::core::{GUID, HRESULT, HSTRING, IInspectable, Interface};

/// How soon a fader is followed
const TICK: Duration = Duration::from_millis(50);
/// How often to look for new processes
const LOOK: Duration = Duration::from_millis(500);
/// For so long, a new device that becomes the default one does so because Windows wants it, and not the user.
const NEW: Duration = Duration::from_secs(10);
/// If Windows moves nothing of an application for so long, it won't.
const PATIENCE: Duration = Duration::from_secs(5);
const ROLES: [ERole; 3] = [eConsole, eMultimedia, eCommunications];

#[link(name = "runtimeobject")]
unsafe extern "system" {
    fn RoGetActivationFactory(class: *mut c_void, iid: *const GUID, factory: *mut *mut c_void) -> HRESULT;
}
type Set = unsafe extern "system" fn(*mut c_void, u32, i32, i32, *mut c_void) -> HRESULT;
type Get = unsafe extern "system" fn(*mut c_void, u32, i32, i32, *mut *mut c_void) -> HRESULT;

/// Which output each application has.
struct Policy(IInspectable);

impl Policy {
    /// From Windows 11 and 10 21H2 on, and before
    const VERSIONS: [u128; 2] = [0xab3d4648_e242_459f_b02f_541c70306324, 0x2a59116d_6c4f_45e0_a74f_707e3fef9258];
    /// The place of `Set` in the table, after the 6 that all have and 19 others. `Get` is the next one.
    const SET: usize = 25;

    fn new() -> Option<Self> {
        com();
        let class = HSTRING::from("Windows.Media.Internal.AudioPolicyConfig");
        Self::VERSIONS.iter().find_map(|version| unsafe {
            let mut factory = std::ptr::null_mut();
            let result =
                RoGetActivationFactory(std::mem::transmute_copy(&class), &GUID::from_u128(*version), &mut factory);
            (result.is_ok() && !factory.is_null()).then(|| Self(IInspectable::from_raw(factory)))
        })
    }
    unsafe fn method(&self, place: usize) -> *const c_void {
        unsafe { *(*self.0.as_raw().cast::<*const *const c_void>()).add(place) }
    }
    /// The path of the output chosen for a process's program. Empty if there is none.
    fn get(&self, process: u32) -> HSTRING {
        let mut path = HSTRING::new();
        unsafe {
            let get: Get = std::mem::transmute(self.method(Self::SET + 1));
            let _ = get(self.0.as_raw(), process, eRender.0, eMultimedia.0, (&raw mut path).cast());
        }
        path
    }
    fn set(&self, process: u32, path: &HSTRING) -> HRESULT {
        // the third one is for calls, which apps ask for themselves
        let set = |role: &ERole| unsafe {
            let set: Set = std::mem::transmute(self.method(Self::SET));
            set(self.0.as_raw(), process, eRender.0, role.0, std::mem::transmute_copy(path))
        };
        ROLES[..2].iter().map(set).find(|r| r.is_err()).unwrap_or_default()
    }
}

fn path(endpoint: &str) -> HSTRING {
    format!(r"\\?\SWD#MMDEVAPI#{endpoint}#{{e6327cad-dcec-4949-ae8a-991e976a79d2}}").into()
}

/// Applications that Windows didn't let us move
fn refused() -> MutexGuard<'static, HashSet<String>> {
    static REFUSED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    REFUSED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether an application can play to the virtual output of its input.
pub fn can_share(app: &str) -> bool {
    static POSSIBLE: OnceLock<bool> = OnceLock::new();
    *POSSIBLE.get_or_init(|| Policy::new().is_some()) && virtual_usb::installed() && !refused().contains(app)
}

/// The default output for each role
#[derive(Default)]
struct Defaults([Option<String>; 3]);

impl Defaults {
    /// Notes changes, and undoes those to a device that's only for the applications in the mixer.
    fn look(&mut self, hidden: &[String], undo: bool) {
        let Ok(ours) = wasapi::own_endpoints() else { return };
        let is_hidden = |id: &str| ours.iter().any(|e| e.id == id && hidden.iter().any(|h| virtual_usb::belongs(e, h)));
        for (role, last) in ROLES.into_iter().zip(&mut self.0) {
            let Some(now) = wasapi::default_output(role) else { continue };
            if !is_hidden(&now) {
                *last = Some(now);
            } else if let Some(last) = last.as_ref().filter(|_| undo) {
                let _ = wasapi::set_default_output(last, role);
            }
        }
    }
}

/// The outputs an application had and has
#[derive(Clone, Debug, PartialEq)]
struct Moved {
    before: String,
    there: String,
}

/// Those that aren't back where they were, by application. One that doesn't run can't be told, and Windows would send
/// it to an output of ours the next time, so this is also kept for the next run of the mixer.
type Away = BTreeMap<String, Moved>;
const AWAY: &str = "moved-apps";

fn load_away() -> Away {
    let text = files::folder().ok().and_then(|f| std::fs::read_to_string(f.join(AWAY)).ok()).unwrap_or_default();
    read_away(&text)
}
fn read_away(text: &str) -> Away {
    let line = |l: &str| {
        let mut parts = l.split('\t').map(String::from);
        Some((parts.next()?, Moved { there: parts.next()?, before: parts.next()? }))
    };
    text.lines().filter_map(line).collect()
}
fn write_away(away: &Away) -> String {
    away.iter().map(|(app, m)| format!("{app}\t{}\t{}\n", m.there, m.before)).collect()
}

struct App {
    want: Routed,
    /// The processes that were told
    moved: HashSet<u32>,
    /// Since when Windows moves none of them
    refusing: Option<Instant>,
    /// The endpoint it plays to and how loud it was made there
    endpoint: Option<String>,
    gain: f32,
}

struct State {
    controls: Arc<Controls>,
    apps: Vec<App>,
    away: Away,
    cables: Vec<Cable>,
    rate: u32,
    /// The devices that aren't meant to be seen
    hidden: Vec<String>,
    /// When there was a new one of those
    new: Option<Instant>,
    defaults: Defaults,
    looked: Option<Instant>,
}

/// How loud Windows has to make an application. It can't make it louder than it is.
fn gain(level: &Level) -> f32 {
    if level.db() > 0.0 {
        level.set_db(0.0);
    }
    let db = level.db();
    if level.mute.load(Relaxed) || db <= Level::MIN_DB { 0.0 } else { 10f32.powf(db / 20.0) }
}

/// Makes what processes play to an endpoint so loud, without touching the volume that they and the user set.
fn set_gain(processes: &[u32], endpoint: &str, gain: f32) {
    for session in apps::sessions(Some(endpoint)).unwrap_or_default() {
        if processes.contains(&session.process) {
            session.set_gain(gain);
        }
    }
}

impl State {
    fn save(&self) {
        // without it, only what a crash leaves behind isn't put right
        let _ = files::folder().and_then(|f| files::write(&f.join(AWAY), &write_away(&self.away)));
    }

    /// Lets an application return to where it was. False if it can't be told now.
    fn send_back(policy: &Policy, app: &str, moved: &Moved) -> bool {
        let there = HSTRING::from(&moved.there);
        let mut told = false;
        for process in apps::processes_of(app) {
            // not if the user has chosen something else since
            told |= policy.get(process) != there || policy.set(process, &HSTRING::from(&moved.before)).is_ok();
        }
        told
    }

    fn remove(&mut self, policy: &Policy, app: App) {
        if let Some(endpoint) = &app.endpoint {
            set_gain(&apps::processes_of(&app.want.app), endpoint, 1.0);
        }
        let key = app.want.app.to_lowercase();
        if self.away.get(&key).is_some_and(|moved| Self::send_back(policy, &app.want.app, moved)) {
            self.away.remove(&key);
            self.save();
        }
    }

    fn set(&mut self, wanted: Vec<Routed>, cables: &[Cable], rate: u32, hidden: Vec<String>) {
        let gone = |a: &App| !wanted.iter().any(|w| w.app.eq_ignore_ascii_case(&a.want.app));
        let (gone, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut self.apps).into_iter().partition(gone);
        self.apps = stay;
        if let Some(policy) = Policy::new().filter(|_| !gone.is_empty()) {
            gone.into_iter().for_each(|app| self.remove(&policy, app));
        }
        for want in wanted {
            match self.apps.iter_mut().find(|a| a.want.app.eq_ignore_ascii_case(&want.app)) {
                Some(app) => {
                    if app.want.cable != want.cable {
                        app.moved.clear();
                    }
                    app.want = want;
                }
                None => {
                    let (moved, refusing, endpoint) = Default::default();
                    self.apps.push(App { want, moved, refusing, endpoint, gain: 1.0 });
                }
            }
        }
        (self.cables, self.rate) = (cables.to_vec(), rate);
        if hidden.iter().any(|h| !self.hidden.contains(h)) {
            // from before they are there
            self.defaults.look(&hidden, false);
            self.new = Some(Instant::now());
        }
        self.hidden = hidden;
    }

    fn step(&mut self, policy: &Policy) {
        let recent = self.new.is_some_and(|t| t.elapsed() < NEW);
        // others mustn't play to a new device for longer than it takes to notice
        let often = if recent { LOOK / 5 } else { LOOK };
        let look = self.looked.is_none_or(|t| t.elapsed() >= often);
        if look {
            self.looked = Some(Instant::now());
            if recent {
                self.defaults.look(&self.hidden, true);
            }
            self.look(policy);
        }
        for app in &mut self.apps {
            let gain = gain(&self.controls.sources[app.want.source]);
            // also for sessions that are new
            if let Some(endpoint) = app.endpoint.as_ref().filter(|_| look || app.gain != gain) {
                set_gain(&apps::processes_of(&app.want.app), endpoint, gain);
                app.gain = gain;
            }
        }
    }

    /// Moves processes that are new, or whose device is.
    fn look(&mut self, policy: &Policy) {
        if self.apps.is_empty() && self.away.is_empty() {
            return;
        }
        let (all, endpoints) = (apps::processes(), wasapi::own_endpoints().unwrap_or_default());
        let mut changed = false;
        for app in &mut self.apps {
            // not before it has its format, as that would interrupt the application again
            let ready = |e: &&wasapi::Endpoint| {
                virtual_usb::belongs(e, &app.want.cable)
                    && self
                        .cables
                        .iter()
                        .any(|c| c.id == app.want.cable && (e.rate, e.channels) == (self.rate, c.channels as u32))
            };
            app.endpoint = endpoints.iter().find(ready).map(|e| e.id.clone());
            let Some(endpoint) = &app.endpoint else {
                // when it returns, all have to be told again
                app.moved.clear();
                continue;
            };
            let there = path(endpoint);
            let processes = apps::belonging_to(&all, &app.want.app);
            app.moved.retain(|p| processes.contains(p));
            let first = app.moved.is_empty();
            let key = app.want.app.to_lowercase();
            let mut failed = None;
            for process in processes.iter().filter(|p| !app.moved.contains(p)).copied().collect::<Vec<_>>() {
                let now = policy.get(process);
                if now == there && first && plays_elsewhere(&processes, endpoint) {
                    // Windows remembered the device from another time, but what plays already hasn't moved
                    let _ = policy.set(process, &HSTRING::new());
                }
                let result = if policy.get(process) == there { HRESULT(0) } else { policy.set(process, &there) };
                if result.is_err() {
                    // one that has just started can't be moved yet
                    failed = Some(result);
                    continue;
                }
                let moved = self.away.entry(key.clone()).or_insert_with(|| {
                    changed = true;
                    Moved { before: now.to_string(), there: String::new() }
                });
                if moved.there != there.to_string() {
                    moved.there = there.to_string();
                    changed = true;
                }
                app.moved.insert(process);
            }
            match failed.filter(|_| app.moved.is_empty()) {
                None => app.refusing = None,
                Some(_) if app.refusing.get_or_insert_with(Instant::now).elapsed() > PATIENCE => {
                    // from now on it's recorded
                    refused().insert(app.want.app.clone());
                }
                _ => {}
            }
        }
        // those that weren't running when they should have returned
        let back = |(key, moved): &(&String, &Moved)| {
            !self.apps.iter().any(|a| a.want.app.eq_ignore_ascii_case(key)) && Self::send_back(policy, key, moved)
        };
        let back: Vec<_> = self.away.iter().filter(back).map(|(key, _)| key.clone()).collect();
        for key in back {
            self.away.remove(&key);
            changed = true;
        }
        if changed {
            self.save();
        }
    }
}

/// Whether some of these processes play, but none to this endpoint.
fn plays_elsewhere(processes: &[u32], endpoint: &str) -> bool {
    let sessions = apps::sessions(None).unwrap_or_default();
    let mut playing = sessions.iter().filter(|s| s.playing && processes.contains(&s.process)).peekable();
    playing.peek().is_some() && playing.all(|s| s.endpoint != endpoint)
}

/// Keeps applications on the outputs of their inputs, as loud as their faders say. When dropped, they return to where
/// they were.
pub struct Router {
    state: Arc<Mutex<State>>,
    thread: Option<(Sender<()>, JoinHandle<()>)>,
}

impl Router {
    pub fn new(controls: Arc<Controls>) -> Self {
        let state = State {
            controls,
            apps: vec![],
            away: load_away(),
            cables: vec![],
            rate: 0,
            hidden: vec![],
            new: None,
            defaults: Defaults::default(),
            looked: None,
        };
        Self { state: Arc::new(Mutex::new(state)), thread: None }
    }

    /// `hidden` are the devices that are only for these applications. To be called before devices come or go.
    pub fn set(&mut self, apps: Vec<Routed>, cables: &[Cable], rate: u32, hidden: Vec<String>) {
        let idle = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.set(apps, cables, rate, hidden);
            state.apps.is_empty() && state.away.is_empty()
        };
        if idle || self.thread.is_some() {
            return;
        }
        let ((stop, stopped), state) = (channel::<()>(), self.state.clone());
        let run = move || {
            let Some(policy) = Policy::new() else { return };
            while stopped.recv_timeout(TICK) == Err(RecvTimeoutError::Timeout) {
                state.lock().unwrap_or_else(|e| e.into_inner()).step(&policy);
            }
        };
        self.thread = std::thread::Builder::new().name("router".into()).spawn(run).ok().map(|t| (stop, t));
    }
}

impl Drop for Router {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.thread.take() {
            drop(stop);
            let _ = thread.join();
        }
        self.state.lock().unwrap_or_else(|e| e.into_inner()).set(vec![], &[], 0, vec![]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_away_is_kept() {
        let moved = |before: &str| Moved { before: before.into(), there: r"\\?\SWD#MMDEVAPI#{0}".into() };
        let away: Away = [("a.exe".into(), moved("")), ("b c.exe".into(), moved("speakers"))].into();
        assert_eq!(read_away(&write_away(&away)), away);
        assert!(read_away("nonsense\n\n").is_empty());
    }

    #[test]
    fn a_fader_goes_no_higher_than_windows_can() {
        let level = Level::default();
        level.set_db(6.0);
        assert_eq!((gain(&level), level.db()), (1.0, 0.0));
        level.set_db(-20.0);
        assert!((gain(&level) - 0.1).abs() < 1e-4);
        level.set_db(Level::MIN_DB);
        assert_eq!(gain(&level), 0.0);
        level.set_db(0.0);
        level.mute.store(true, Relaxed);
        assert_eq!(gain(&level), 0.0);
    }
}

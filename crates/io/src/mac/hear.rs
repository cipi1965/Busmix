//! Applications that record a bus: one microphone, the Mac's default input meanwhile, from which the driver gives each
//! application its bus. All others get a real microphone through it, which is open only while one of them records.

use super::*;
use crate::{Hears, Listener, Routed};
use busmix_engine::Controls;
use std::sync::atomic::AtomicBool;
use std::thread::{JoinHandle, Thread, park_timeout};
use std::time::{Duration, Instant};

/// Whether applications can be given a microphone
pub const HEARS: bool = true;
/// Whether all others get theirs through us, so that there's a choice
pub const PASSES: bool = true;

const ID: &str = "shared-microphone";
const UID: &str = "busmix:shared-microphone";
const NAME: &str = "Busmix Microphone";
/// How often to look who records: while somebody does, and otherwise. A start is also told.
const PAUSES: [Duration; 2] = [Duration::from_millis(150), Duration::from_secs(1)];
/// How long the real microphone stays open after the last one
const LINGER: Duration = Duration::from_secs(2);
/// Another program may want its own default input all the time. Then it gets that.
const FIGHTS: (usize, Duration) = (5, Duration::from_secs(10));

/// The driver's line for that microphone, or nothing. Held while the driver's list changes.
pub(super) static LINE: Mutex<String> = Mutex::new(String::new());
/// The default input that isn't the one from here: what the others get, if nothing else was chosen
static USUAL: Mutex<Option<String>> = Mutex::new(None);

/// The applications that could record
pub fn recorders() -> Result<Vec<App>> {
    Ok(apps()?.into_iter().map(|a| App { playing: false, ..a }).collect())
}

/// The name of the microphone that's the default, or would be without us.
pub fn usual_microphone() -> Option<String> {
    let now = default_input()?;
    let usual = if text(now, kAudioDevicePropertyDeviceUID)? == UID { find(lock(&USUAL).as_deref()?)? } else { now };
    text(usual, kAudioObjectPropertyName)
}

fn default_input() -> Option<AudioObjectID> {
    get(SYSTEM, kAudioHardwarePropertyDefaultInputDevice, GLOBAL).filter(|d| *d != kAudioObjectUnknown)
}

/// The bundle identifier of the application that's responsible for a process. Safari, for one, records in a process that
/// isn't named after it.
fn responsible(pid: i32) -> Option<String> {
    type Ask = unsafe extern "C" fn(i32) -> i32;
    static ASK: OnceLock<Option<Ask>> = OnceLock::new();
    // not in Apple's headers, so it may be gone one day
    let ask = (*ASK.get_or_init(|| {
        let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"responsibility_get_pid_responsible_for_pid".as_ptr()) };
        (!found.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, Ask>(found) })
    }))?;
    let parent = unsafe { ask(pid) };
    if parent <= 0 || parent == pid {
        return None;
    }
    autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(parent)?;
        app.bundleIdentifier().map(|b| b.to_string())
    })
}

/// A program that records
struct Recording {
    bundle: String,
    /// That it belongs to, if its name doesn't say so
    of: Option<String>,
    /// The UIDs of its microphones
    from: Vec<String>,
}

/// Which of the chosen applications a program belongs to. The one that says most about it.
fn chosen<'a>(bundle: &str, of: Option<&str>, hears: &'a [Hears]) -> Option<&'a Hears> {
    let fits = hears.iter().filter(|h| [Some(bundle), of].into_iter().flatten().any(|n| belongs(n, &h.app)));
    fits.max_by_key(|h| h.app.len())
}

/// Somebody who uses audio. That stays the same as long as they do, and asking everyone takes a while.
#[derive(Clone)]
struct Program {
    object: AudioObjectID,
    pid: i32,
    bundle: String,
    of: Option<String>,
}

fn programs() -> Vec<Program> {
    static KNOWN: Mutex<Vec<Program>> = Mutex::new(vec![]);
    let now = list::<AudioObjectID>(SYSTEM, kAudioHardwarePropertyProcessObjectList, GLOBAL);
    let mut known = lock(&KNOWN);
    known.retain(|p| now.contains(&p.object));
    let me = std::process::id() as i32;
    for object in now {
        if known.iter().any(|p| p.object == object) {
            continue;
        }
        let Some(pid) = get::<i32>(object, kAudioProcessPropertyPID, GLOBAL) else { continue };
        let bundle = text(object, kAudioProcessPropertyBundleID).filter(|b| !b.is_empty());
        let Some(bundle) = bundle.or_else(|| executable(pid)) else { continue };
        known.push(Program { object, pid, bundle, of: responsible(pid) });
    }
    known.iter().filter(|p| p.pid != me).cloned().collect()
}

/// Those that record now
fn recording(programs: &[Program]) -> Vec<Recording> {
    let records = |p: &&Program| get::<u32>(p.object, kAudioProcessPropertyIsRunningInput, GLOBAL) == Some(1);
    let all = programs.iter().filter(records).map(|p| {
        let devices = list::<AudioObjectID>(p.object, kAudioProcessPropertyDevices, INPUT);
        let from = devices.into_iter().filter(|d| channels(*d, INPUT) > 0);
        let from = from.filter_map(|d| text(d, kAudioDevicePropertyDeviceUID)).collect();
        Recording { bundle: p.bundle.clone(), of: p.of.clone(), from }
    });
    all.collect()
}

/// Who records, and what of it is from our virtual microphones.
pub fn listeners(hears: &[Hears], cables: &[String]) -> Vec<Listener> {
    sort_out(recording(&programs()), hears, cables)
}

fn sort_out(recording: Vec<Recording>, hears: &[Hears], cables: &[String]) -> Vec<Listener> {
    let mut all: Vec<Listener> = vec![];
    for r in recording {
        let chosen = chosen(&r.bundle, r.of.as_deref(), hears);
        let app = match chosen {
            Some(h) => h.app.clone(),
            None => r.bundle.split(".helper").next().unwrap_or(&r.bundle).to_owned(),
        };
        let at = all.iter().position(|l| l.app == app).unwrap_or_else(|| {
            all.push(Listener { app, ..Default::default() });
            all.len() - 1
        });
        for uid in &r.from {
            let cable = if uid == UID { chosen.map(|h| h.cable.as_str()) } else { uid.strip_prefix("busmix:") };
            match cable.filter(|c| cables.iter().any(|k| k == c)) {
                Some(c) if all[at].hears.iter().any(|h| h == c) => {}
                Some(c) => all[at].hears.push(c.into()),
                None => all[at].others = true,
            }
        }
    }
    all
}

/// What the driver has to know: who gets which cable. `others` is the UID of the microphone for all others.
fn line(hears: &[Hears], processes: &[(i32, String)], others: Option<&str>) -> String {
    let gives = hears.iter().map(|h| (h.app.clone(), h.cable.clone()));
    let gives = gives.chain(processes.iter().map(|(pid, cable)| (format!("pid:{pid}"), cable.clone())));
    // one of ours needs no way around
    let ours = others.and_then(|o| o.strip_prefix("busmix:")).map(|id| ("*".to_owned(), id.to_owned()));
    let gives: String = gives.chain(ours).map(|(app, cable)| format!("\t{app}={cable}")).collect();
    format!("app\t{ID}\t{NAME}{gives}\n")
}

/// Changes only that line of the driver's list.
fn tell(new: String) {
    let mut line = lock(&LINE);
    if *line == new {
        return;
    }
    *line = new;
    let Some(driver) = driver() else { return };
    let Some(now) = text(driver, LIST) else { return };
    let rest: String = now.split_inclusive('\n').filter(|l| !l.starts_with("app\t")).collect();
    // an older driver refuses it, and `set_cables` says so
    let _ = send(driver, &(rest + &line));
}

/// The real microphone on its way to the others: an aggregate device of it and the mixer's side of ours, so that Core
/// Audio keeps the two in step.
struct Pass {
    from: String,
    device: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    /// The two channels to take
    channels: *mut [usize; 2],
}

impl Drop for Pass {
    fn drop(&mut self) {
        unsafe {
            if self.proc_id.is_some() {
                // both wait for a running callback
                AudioDeviceStop(self.device, self.proc_id);
                AudioDeviceDestroyIOProcID(self.device, self.proc_id);
            }
            AudioHardwareDestroyAggregateDevice(self.device);
            drop(Box::from_raw(self.channels));
        }
    }
}

unsafe extern "C-unwind" fn pass(
    _: AudioObjectID,
    _: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    channels: *mut c_void,
) -> i32 {
    unsafe {
        let from = *channels.cast::<[usize; 2]>();
        for (to, from) in from.into_iter().enumerate() {
            let Some((to, to_step, frames)) = channel(buffers(output), to) else { continue };
            let from = channel(buffers(input), from).filter(|f| f.2 >= frames);
            for i in 0..frames {
                *to.add(i * to_step) = from.map_or(0.0, |(from, step, _)| *from.add(i * step));
            }
        }
    }
    0
}

impl Pass {
    fn open(from: &str) -> Result<Self> {
        let microphone = find(from).ok_or("not connected")?;
        let count = channels(microphone, INPUT) as usize;
        if count == 0 {
            return Err("the device has no inputs".into());
        }
        let pair = stereo(microphone, INPUT).map(|c| c.min(count - 1));
        let (ours, theirs) = (CFString::from_str(&mixer_uid(ID)), CFString::from_str(from));
        let yes = CFBoolean::new(true);
        let first = dictionary(&[(kAudioSubDeviceUIDKey, &ours)]);
        let second = dictionary(&[(kAudioSubDeviceUIDKey, &theirs), (kAudioSubDeviceDriftCompensationKey, yes)]);
        let both = CFArray::from_objects(&[&*first, &*second]);
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let uid = format!("busmix:pass:{}:{}", std::process::id(), COUNT.fetch_add(1, Relaxed));
        let description = dictionary(&[
            (kAudioAggregateDeviceUIDKey, &CFString::from_str(&uid)),
            (kAudioAggregateDeviceNameKey, &CFString::from_str("Busmix microphone for others")),
            (kAudioAggregateDeviceIsPrivateKey, yes),
            (kAudioAggregateDeviceMainSubDeviceKey, &ours),
            (kAudioAggregateDeviceSubDeviceListKey, &both),
        ]);
        let mut device = 0;
        let status = unsafe { AudioHardwareCreateAggregateDevice(description.as_opaque(), NonNull::from(&mut device)) };
        check(status, "passing the microphone on")?;
        let mut this = Self { from: from.into(), device, proc_id: None, channels: Box::into_raw(Box::new(pair)) };
        // it takes a moment to get its streams
        for _ in 0..50 {
            if channels(device, INPUT) as usize >= count && channels(device, OUTPUT) >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        check_format(device, true)?;
        check_format(device, false)?;
        let [least, most] = limits(device);
        set(device, kAudioDevicePropertyBufferFrameSize, GLOBAL, &256.clamp(least, most), 4);
        let made = NonNull::from(&mut this.proc_id);
        check(
            unsafe { AudioDeviceCreateIOProcID(device, Some(pass), this.channels.cast(), made) },
            "opening the microphone",
        )?;
        // the microphone's device may have outputs too: only ours is played to
        use_some_streams(device, this.proc_id, OUTPUT, |n| n == 0);
        check(unsafe { AudioDeviceStart(device, this.proc_id) }, "starting the microphone")?;
        Ok(this)
    }
    fn runs(&self) -> bool {
        get::<u32>(self.device, kAudioDevicePropertyDeviceIsAlive, GLOBAL) == Some(1)
    }
}

/// What's wanted of the thread
#[derive(Clone, Default, PartialEq)]
struct Wish {
    hears: Vec<Hears>,
    /// The UID of the microphone for all others, or none for the default input
    others: Option<String>,
}

struct Shared {
    wish: Mutex<Wish>,
    ends: AtomicBool,
}

/// Keeps the default input and the real microphone right, until it's dropped. Then all is as before.
struct Keeper {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.shared.ends.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

impl Keeper {
    fn start(wish: Wish) -> Option<Self> {
        let shared = Arc::new(Shared { wish: Mutex::new(wish), ends: AtomicBool::new(false) });
        let its = shared.clone();
        let thread = std::thread::Builder::new().name("busmix microphone".into()).spawn(move || keep(&its)).ok()?;
        let (wakes, still): (Thread, _) = (thread.thread().clone(), Arc::downgrade(&shared));
        watch(Box::new(move || {
            wakes.unpark();
            still.strong_count() > 0
        }));
        Some(Self { shared, thread: Some(thread) })
    }
}

/// A real microphone, if the one that should be used is gone
fn built_in() -> Option<String> {
    let real = |d: &Device| !d.own && d.inputs > 0;
    let devices = devices().unwrap_or_default();
    let found = devices.iter().find(|d| real(d) && d.built_in).or_else(|| devices.iter().find(|d| real(d)));
    found.map(|d| d.id.clone())
}

fn make_default(device: AudioObjectID) {
    set(SYSTEM, kAudioHardwarePropertyDefaultInputDevice, GLOBAL, &device, 4);
}

fn keep(shared: &Shared) {
    let mut taken: Vec<Instant> = vec![];
    let mut passing: Option<Pass> = None;
    let (mut heard, mut retry): (Option<Instant>, Option<Instant>) = (None, None);
    // whose start is told
    let mut told = 0;
    while !shared.ends.load(Relaxed) {
        let wish = lock(&shared.wish).clone();
        let usual = lock(&USUAL).clone();
        let there = |uid: &String| find(uid).is_some();
        let others = wish.others.clone().filter(there).or(usual.filter(there)).or_else(built_in);
        let programs = programs();
        // those the driver can't know by their names
        let hidden = programs.iter().filter_map(|p| {
            let chosen = chosen(&p.bundle, p.of.as_deref(), &wish.hears)?;
            (!belongs(&p.bundle, &chosen.app)).then(|| (p.pid, chosen.cable.clone()))
        });
        tell(line(&wish.hears, &hidden.collect::<Vec<_>>(), others.as_deref()));

        let Some(device) = find(UID) else {
            passing = None;
            park_timeout(PAUSES[0]);
            continue;
        };
        if told != device {
            let what = address(kAudioDevicePropertyDeviceIsRunningSomewhere, GLOBAL);
            let wakes = Some(something_changed as _);
            unsafe { AudioObjectAddPropertyListener(device, NonNull::from(&what), wakes, std::ptr::null_mut()) };
            told = device;
        }
        if let Some(now) = default_input().filter(|d| *d != device) {
            // the user chose another one, or macOS did for a new headset: that's for the others
            let uid = text(now, kAudioDevicePropertyDeviceUID);
            let other = uid.is_some() && *lock(&USUAL) != uid;
            if other {
                *lock(&USUAL) = uid;
            }
            taken.retain(|t| t.elapsed() < FIGHTS.1);
            if taken.len() < FIGHTS.0 {
                taken.push(Instant::now());
                make_default(device);
                // it takes a moment
                park_timeout(PAUSES[0]);
                continue;
            }
        }

        let runs = get::<u32>(device, kAudioDevicePropertyDeviceIsRunningSomewhere, GLOBAL) == Some(1);
        let other = |r: &Recording| {
            r.from.iter().any(|f| f == UID) && chosen(&r.bundle, r.of.as_deref(), &wish.hears).is_none()
        };
        let real = others.filter(|o| !o.starts_with("busmix:"));
        if runs && real.is_some() && recording(&programs).iter().any(other) {
            heard = Some(Instant::now());
        }
        let real = real.filter(|_| heard.is_some_and(|h| h.elapsed() < LINGER));
        if passing.as_ref().is_some_and(|p| real.as_ref() != Some(&p.from) || !p.runs()) {
            passing = None;
            retry = None;
        }
        if let Some(real) = real.filter(|_| passing.is_none() && retry.is_none_or(|r| Instant::now() >= r)) {
            passing = Pass::open(&real).ok();
            retry = Some(Instant::now() + LINGER);
        }
        park_timeout(PAUSES[!runs as usize]);
    }

    // applications move to it before theirs goes, and hear it from here until then
    if find(UID).is_some_and(|ours| default_input() == Some(ours)) {
        let usual = lock(&USUAL).clone();
        if let Some(before) = usual.as_deref().and_then(find).or_else(|| find(&built_in()?)) {
            make_default(before);
            // it takes a moment
            let moved = Instant::now();
            while default_input() != Some(before) && moved.elapsed() < LINGER {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    tell(String::new());
    drop(passing);
}

/// Gives applications the buses they're to record.
#[derive(Default)]
pub struct Router {
    keeper: Option<Keeper>,
}

impl Router {
    pub fn new(_controls: Arc<Controls>) -> Self {
        Self::default()
    }
    /// Each application is heard by itself, so the virtual outputs need nothing.
    pub fn set(
        &mut self,
        _apps: Vec<Routed>,
        hears: Vec<Hears>,
        others: Option<String>,
        _cables: &[Cable],
        _rate: u32,
        _hidden: Vec<String>,
    ) {
        if hears.is_empty() {
            self.keeper = None;
            return;
        }
        let wish = Wish { hears, others };
        match &self.keeper {
            Some(keeper) => {
                *lock(&keeper.shared.wish) = wish;
                if let Some(thread) = &keeper.thread {
                    thread.thread().unpark();
                }
            }
            None => {
                // an earlier one's choice may be old by now
                *lock(&USUAL) =
                    default_input().and_then(|d| text(d, kAudioDevicePropertyDeviceUID)).filter(|u| u != UID);
                self.keeper = Keeper::start(wish);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hears(app: &str, cable: &str) -> Hears {
        Hears { app: app.into(), cable: cable.into() }
    }

    #[test]
    fn the_driver_is_told_who_hears_what() {
        let all = [hears("com.example.calls", "b1"), hears("com.example.browser", "b2")];
        let start = "app\tshared-microphone\tBusmix Microphone\tcom.example.calls=b1\tcom.example.browser=b2";
        assert_eq!(line(&all, &[], Some("BuiltIn")), format!("{start}\n"));
        assert_eq!(line(&all, &[(7, "b2".into())], Some("busmix:b3")), format!("{start}\tpid:7=b2\t*=b3\n"));
    }

    #[test]
    fn recordings_are_sorted_out() {
        let program = |bundle: &str, of: Option<&str>, from: &[&str]| Recording {
            bundle: bundle.into(),
            of: of.map(Into::into),
            from: from.iter().map(|f| (*f).into()).collect(),
        };
        let all = vec![
            program("com.example.Calls.helper.Renderer", None, &[UID]),
            program("com.example.web", Some("com.example.browser"), &[UID]),
            program("com.example.other", None, &[UID]),
            program("com.example.studio", None, &["busmix:b2", "BuiltIn"]),
            program("com.example.callsign", None, &["BuiltIn"]),
        ];
        let chosen = [hears("com.example.calls", "b1"), hears("com.example.browser", "b2")];
        let found = sort_out(all, &chosen, &["b1".into(), "b2".into()]);
        let found: Vec<_> =
            found.iter().map(|l| (l.app.strip_prefix("com.example.").unwrap(), l.hears.join(" "), l.others)).collect();
        let expected = [
            ("calls", "b1", false),
            ("browser", "b2", false),
            ("other", "", true),
            ("studio", "b2", true),
            ("callsign", "", true),
        ];
        assert_eq!(found, expected.map(|(app, hears, others)| (app, hears.to_owned(), others)));
    }
}

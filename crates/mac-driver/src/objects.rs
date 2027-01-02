//! The devices and streams, and their properties.

use crate::ring::{PAIRS, Ring};
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, MutexGuard};

/// What the devices run at unless the list says otherwise
pub const RATE: u32 = 48_000;
/// What they can run at
const RATES: [u32; 3] = [44_100, RATE, 96_000];
/// Frames between the clock's reference points. At least 10923.
const PERIOD: u32 = 16_384;
pub const PLUG_IN: AudioObjectID = 1;
const MAIN: u32 = kAudioObjectPropertyElementMain;
/// The most cables there can be
pub const MAX: usize = 64;

/// A property of the plug-in: the list of cables, as text. Setting it adds, removes and renames devices.
pub const LIST: u32 = u32::from_be_bytes(*b"bmxl");
const CF_STRING: u32 = u32::from_be_bytes(*b"cfst");

#[derive(Clone, Debug, PartialEq)]
pub struct Cable {
    /// Never changes, so that applications recognise the device under a new name. The UID of the device they see is
    /// `busmix:` and this; the mixer's side has `:mixer` after it.
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// Of channels: 1 to 4
    pub pairs: u32,
    /// For [`Kind::Shared`]: applications, and the IDs of the microphones they get. `*` is for all others; without it
    /// they get what the mixer plays to this one.
    pub gives: Vec<(String, String)>,
    /// For [`Kind::Output`]: it has a volume and a mute, for the system's volume buttons. They change nothing here: the
    /// mixer follows them. It's there only while the program that wants it runs.
    pub volume: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Applications play to it
    Output,
    /// They record from it
    Microphone,
    /// One that only a shared one gives to applications
    Hidden,
    /// It gives each application another microphone. It's there only while the program that wants it runs.
    Shared,
}

impl Kind {
    const ALL: [(Kind, &str); 4] =
        [(Kind::Output, "out"), (Kind::Microphone, "mic"), (Kind::Hidden, "own"), (Kind::Shared, "app")];

    /// An output with a volume
    const VOLUME: &str = "vol";

    fn microphone(self) -> bool {
        self != Kind::Output
    }
}

/// The rate of all devices, and the cables.
#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    pub rate: u32,
    pub cables: Vec<Cable>,
}

/// One line for each cable: `mic`, `out` or `own` (a hidden microphone), its ID and its name, and its number of channels
/// if that isn't 2, with tabs in between. `app` is a shared microphone: after its name comes what it gives to whom, such
/// as `com.example.calls=b1`. `vol` is an `out` with a volume. Before them there can be one
/// with `rate` and the sample rate, if it isn't the usual one. None if anything is wrong.
pub fn parse(text: &str) -> Option<Setup> {
    let mut ids = HashSet::new();
    let cable = |line: &str| {
        let mut parts = line.split('\t');
        let (kind, id, name) = (parts.next()?, parts.next()?, parts.next()?);
        let volume = kind == Kind::VOLUME;
        let kind = if volume { Kind::Output } else { Kind::ALL.iter().find(|(_, word)| *word == kind)?.0 };
        let known = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let gives = if kind == Kind::Shared {
            let give = |part: &str| {
                let (app, id) = part.rsplit_once('=')?;
                let valid = !app.is_empty() && !app.chars().any(char::is_control) && id.chars().all(known);
                valid.then(|| (app.to_owned(), id.to_owned()))
            };
            parts.by_ref().map(give).collect::<Option<_>>()?
        } else {
            vec![]
        };
        let pairs = match parts.next() {
            Some(channels) => {
                channels.parse().ok().filter(|c| c % 2 == 0 && (4..=2 * PAIRS as u32).contains(c)).map(|c| c / 2)?
            }
            None => 1,
        };
        let valid = parts.next().is_none()
            && (1..=64).contains(&id.len())
            && id.chars().all(known)
            && (1..=64).contains(&name.chars().count())
            && !name.chars().any(char::is_control)
            && ids.insert(id.to_owned());
        valid.then(|| Cable { id: id.into(), name: name.into(), kind, pairs, gives, volume })
    };
    // more than any valid list needs
    if text.len() > MAX * 400 {
        return None;
    }
    let (rate, text) = match text.strip_prefix("rate\t") {
        Some(rest) => {
            let (rate, cables) = rest.split_once('\n').unwrap_or((rest, ""));
            (rate.parse().ok().filter(|r| RATES.contains(r))?, cables)
        }
        None => (RATE, text),
    };
    let cables: Option<Vec<_>> = text.lines().map(cable).collect();
    let shared = |c: &[Cable]| c.iter().filter(|c| c.kind == Kind::Shared).count();
    cables.filter(|c| c.len() <= MAX && shared(c) <= 1).map(|cables| Setup { rate, cables })
}

/// Where a cable's audio is. Audio threads read only this, never the names.
struct Slot {
    /// 0 if free, otherwise its number (see `Side`), then two bits for its pairs less one, and two for its kind
    state: AtomicU32,
    running: [AtomicU32; 2],
    /// Of both sides. While Core Audio changes one after the other they differ, and the sample times are so far apart
    /// that nothing of one is heard on the other.
    rates: [AtomicU32; 2],
    /// Whether it has a volume, which that is in dB (as bits), and whether it's muted
    has_volume: AtomicBool,
    volume: AtomicU32,
    muted: AtomicBool,
    ring: Ring,
}
static SLOTS: [Slot; MAX] = [const {
    Slot {
        state: AtomicU32::new(0),
        running: [const { AtomicU32::new(0) }; 2],
        rates: [const { AtomicU32::new(RATE) }; 2],
        has_volume: AtomicBool::new(false),
        volume: AtomicU32::new(0),
        muted: AtomicBool::new(false),
        ring: Ring::new(),
    }
}; MAX];
static CLOCK_START: AtomicU64 = AtomicU64::new(0);

/// The cables there are, in the order of the list.
struct Cables {
    all: Vec<(u32, Cable)>,
    /// How many there ever were
    count: u32,
    /// What all are to run at
    rate: u32,
}
static CABLES: Mutex<Cables> = Mutex::new(Cables { all: vec![], count: 0, rate: RATE });

fn cables() -> MutexGuard<'static, Cables> {
    CABLES.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn list_text() -> String {
    text_of(|_| true, true)
}
/// What may come back after a restart: nobody would play to a shared microphone then, or follow a volume.
pub fn lasting_text() -> String {
    text_of(|c| c.kind != Kind::Shared, false)
}
fn text_of(which: impl Fn(&Cable) -> bool, volumes: bool) -> String {
    let line = |c: &Cable| {
        let channels = if c.pairs == 1 { String::new() } else { format!("\t{}", 2 * c.pairs) };
        let gives: String = c.gives.iter().map(|(app, id)| format!("\t{app}={id}")).collect();
        let kind = match Kind::ALL.iter().find(|(k, _)| *k == c.kind) {
            Some(_) if c.volume && volumes => Kind::VOLUME,
            found => found.map_or("", |(_, word)| word),
        };
        format!("{kind}\t{}\t{}{channels}{gives}\n", c.id, c.name)
    };
    let cables = cables();
    let rate = if cables.rate == RATE { String::new() } else { format!("rate\t{}\n", cables.rate) };
    rate + &cables.all.iter().map(|(_, c)| c).filter(|c| which(c)).map(line).collect::<String>()
}
/// The cables without the shared microphone and outputs with a volume, if there are any. The system was kept at those,
/// and finds another one itself when they're gone.
pub fn unshared() -> Option<Setup> {
    let now = cables();
    let all = now.all.iter().map(|(_, c)| c);
    let cables: Vec<_> = all.filter(|c| c.kind != Kind::Shared && !c.volume).cloned().collect();
    (cables.len() < now.all.len()).then_some(Setup { rate: now.rate, cables })
}

/// What Core Audio has to hear about after a change.
#[derive(Default, PartialEq)]
pub struct Changes {
    pub devices: bool,
    /// Applications get other microphones
    pub gives: bool,
    /// The devices and streams with another name
    pub renamed: Vec<AudioObjectID>,
    /// The devices that got or lost their volume
    pub volumes: Vec<AudioObjectID>,
    /// The devices that need another rate, and which. That happens only when Core Audio has stopped them.
    pub rates: Vec<(AudioObjectID, u32)>,
}

/// Makes the cables those of a list. Cables with the same ID, kind and channels stay, and so does all audio in them.
pub fn set(Setup { rate, cables: list }: Setup) -> Changes {
    let mut now = cables();
    let new_rate = std::mem::replace(&mut now.rate, rate) != rate;
    let mut changes = Changes::default();
    let mut old = std::mem::take(&mut now.all);
    let before: Vec<u32> = old.iter().map(|(n, _)| *n).collect();
    let mut kept = vec![];
    for cable in list {
        let what = |c: &Cable| (c.id.clone(), c.kind, c.pairs);
        let same = old.iter().position(|(_, c)| what(c) == what(&cable));
        let number = same.map(|i| {
            let (number, was) = old.swap_remove(i);
            let sides = [false, true].map(|mixer| Side { number, mixer, kind: cable.kind, pairs: cable.pairs });
            changes.gives |= was.gives != cable.gives;
            if was.volume != cable.volume {
                SLOTS[number as usize % MAX].has_volume.store(cable.volume, SeqCst);
                changes.volumes.push(sides[0].device());
            }
            if new_rate {
                changes.rates.extend(sides.iter().map(|s| (s.device(), rate)));
            }
            if was.name != cable.name {
                changes.renamed.extend(sides.iter().flat_map(|s| [s.device(), s.device() + 1]));
            }
            number
        });
        kept.push((number, cable));
    }
    for (number, _) in old {
        SLOTS[number as usize % MAX].state.store(0, SeqCst);
    }
    for (number, cable) in kept {
        let number = number.or_else(|| {
            // Always a new number, so that Core Audio never takes one device for another. The slot follows from it.
            let next =
                (1..=MAX as u32).map(|n| now.count + n).find(|n| SLOTS[*n as usize % MAX].state.load(SeqCst) == 0)?;
            now.count = next;
            let slot = &SLOTS[next as usize % MAX];
            slot.running.iter().for_each(|r| r.store(0, SeqCst));
            slot.rates.iter().for_each(|r| r.store(rate, SeqCst));
            slot.has_volume.store(cable.volume, SeqCst);
            slot.volume.store(0f32.to_bits(), SeqCst);
            slot.muted.store(false, SeqCst);
            slot.ring.clear();
            slot.state.store(next << 4 | (cable.pairs - 1) << 2 | cable.kind as u32, SeqCst);
            Some(next)
        });
        now.all.extend(number.map(|n| (n, cable)));
    }
    changes.devices = before != now.all.iter().map(|(n, _)| *n).collect::<Vec<_>>();
    give(&now, &mut clients());
    changes
}

/// A program that Core Audio has told a shared microphone about.
struct Client {
    device: AudioObjectID,
    id: u32,
    pid: i32,
    /// Its bundle identifier, or the name of its file if it has none
    name: String,
}
static CLIENTS: Mutex<Vec<Client>> = Mutex::new(vec![]);

fn clients() -> MutexGuard<'static, Vec<Client>> {
    CLIENTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Which cable a client hears, for audio threads: its device and ID, and the cable's number, or 0 for none.
struct Gift {
    to: AtomicU64,
    cable: AtomicU32,
}
const GIFTS: usize = 2048;
static GIVEN: [Gift; GIFTS] = [const { Gift { to: AtomicU64::new(0), cable: AtomicU32::new(0) } }; GIFTS];
/// How many of them may be in use
static LAST: AtomicU32 = AtomicU32::new(0);

fn key(device: AudioObjectID, client: u32) -> u64 {
    (device as u64) << 32 | client as u64
}

/// Whether a program belongs to an application: helpers are named after it.
fn belongs(program: &str, app: &str) -> bool {
    let (program, app) = (program.to_lowercase(), app.to_lowercase());
    program.strip_prefix(&app).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// Notes what every client hears. One that isn't noted hears nothing, never what's for another.
fn give(cables: &Cables, clients: &mut Vec<Client>) {
    let shared = cables.all.iter().find(|(_, c)| c.kind == Kind::Shared);
    let Some((number, shared)) = shared else {
        clients.clear();
        GIVEN.iter().for_each(|g| g.to.store(0, Release));
        LAST.store(0, Release);
        return;
    };
    let device = Side { number: *number, kind: Kind::Shared, mixer: false, pairs: shared.pairs }.device();
    clients.retain(|c| c.device == device);
    let hears = |client: &Client| {
        let process = format!("pid:{}", client.pid);
        let own = shared.gives.iter().filter(|(app, _)| *app == process || belongs(&client.name, app));
        // the one that says most about it
        let own = own.max_by_key(|(app, _)| (*app == process, app.len()));
        match own.or_else(|| shared.gives.iter().find(|(app, _)| app == "*")) {
            // nothing if that microphone is gone
            Some((_, id)) => {
                let found = cables.all.iter().find(|(_, c)| c.id == *id && c.kind.microphone());
                found.map_or(0, |(n, _)| *n)
            }
            None => *number,
        }
    };
    let wanted: Vec<_> = clients.iter().map(|c| (key(c.device, c.id), hears(c))).collect();
    // those that stay keep their place, so that they never miss one
    for g in &GIVEN[..LAST.load(Acquire) as usize] {
        let to = g.to.load(Acquire);
        match wanted.iter().find(|(k, _)| *k == to) {
            Some((_, cable)) => g.cable.store(*cable, Release),
            None => g.to.store(0, Release),
        }
    }
    for (to, cable) in wanted {
        if GIVEN.iter().any(|g| g.to.load(Acquire) == to) {
            continue;
        }
        let Some(free) = GIVEN.iter().position(|g| g.to.load(Acquire) == 0) else { return };
        GIVEN[free].cable.store(cable, Release);
        GIVEN[free].to.store(to, Release);
        LAST.fetch_max(free as u32 + 1, AcqRel);
    }
}

/// Core Audio says which programs there are before they record.
pub fn add_client(id: AudioObjectID, client: u32, pid: i32, name: Option<String>) -> bool {
    let Some(side) = device(id) else { return false };
    if side.kind == Kind::Shared && !side.mixer {
        let name = name.filter(|n| !n.is_empty()).or_else(|| program(pid)).unwrap_or_default();
        let cables = cables();
        let mut clients = clients();
        clients.retain(|c| (c.device, c.id) != (id, client));
        clients.push(Client { device: id, id: client, pid, name });
        give(&cables, &mut clients);
    }
    true
}
pub fn remove_client(id: AudioObjectID, client: u32) -> bool {
    let Some(side) = device(id) else { return false };
    if side.kind == Kind::Shared && !side.mixer {
        let cables = cables();
        let mut clients = clients();
        clients.retain(|c| (c.device, c.id) != (id, client));
        give(&cables, &mut clients);
    }
    true
}
/// Whether this is the shared microphone that applications see
pub fn is_shared(id: AudioObjectID) -> bool {
    device(id).is_some_and(|side| side.kind == Kind::Shared && !side.mixer)
}
/// Whether a device is there only while the program that wants it runs
pub fn needs_owner(id: AudioObjectID) -> bool {
    is_shared(id) || device(id).is_some_and(Side::has_volume)
}

fn program(pid: i32) -> Option<String> {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let len = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let path = std::str::from_utf8(path.get(..usize::try_from(len).ok()?)?).ok()?;
    path.rsplit('/').next().map(str::to_owned)
}

/// What a client of the shared microphone hears: the first two channels of its cable.
pub fn read_shared(device: AudioObjectID, client: u32, time: i64, audio: &mut [[f32; 2]]) {
    let given = &GIVEN[..LAST.load(Acquire) as usize];
    let number = given.iter().find(|g| g.to.load(Acquire) == key(device, client)).map(|g| g.cable.load(Acquire));
    let slot = number.filter(|n| *n != 0).map(|n| (n, &SLOTS[n as usize % MAX]));
    let state = slot.map(|(n, s)| (n, s.state.load(Acquire), &s.ring));
    match state.filter(|(n, state, _)| state >> 4 == *n) {
        Some((_, state, ring)) => ring.read_first(time, (state >> 2 & 3) as usize + 1, audio),
        None => audio.fill([0.0; 2]),
    }
}

/// A cable has up to six objects, and eight numbers for them, from 2 on: the device applications see, its stream, the same
/// for the mixer, and the volume and mute of the first one.
#[derive(Clone, Copy, PartialEq)]
enum Object {
    PlugIn,
    Device(Side),
    Stream(Side),
    Volume(Side),
    Mute(Side),
}
/// From one cable's objects to the next one's
const STRIDE: u32 = 8;
/// From a device to its controls
const VOLUME: u32 = 4;
const MUTE: u32 = 5;

/// One end of a cable.
#[derive(Clone, Copy, PartialEq)]
struct Side {
    /// Counts all cables there ever were, from 1
    number: u32,
    kind: Kind,
    mixer: bool,
    pairs: u32,
}

impl Side {
    fn device(self) -> AudioObjectID {
        2 + STRIDE * self.number + 2 * self.mixer as u32
    }
    fn slot(self) -> &'static Slot {
        &SLOTS[self.number as usize % MAX]
    }
    fn rate(self) -> f64 {
        self.slot().rates[self.mixer as usize].load(Acquire) as f64
    }
    fn has_volume(self) -> bool {
        self.kind == Kind::Output && !self.mixer && self.slot().has_volume.load(Acquire)
    }
    fn controls(self) -> Vec<AudioObjectID> {
        if self.has_volume() { vec![self.device() + VOLUME, self.device() + MUTE] } else { vec![] }
    }
    fn input(self) -> bool {
        self.kind.microphone() != self.mixer
    }
    /// Something of its cable, unless that has just been removed.
    fn cable(self, f: impl Fn(&Cable) -> String) -> Result<String, Failure> {
        let cables = cables();
        cables.all.iter().find(|(n, _)| *n == self.number).map(|(_, c)| f(c)).ok_or(Failure::Object)
    }
    fn uid(self) -> Result<String, Failure> {
        self.cable(|c| uid(c, self.mixer))
    }
    fn name(self) -> Result<String, Failure> {
        self.cable(|c| format!("{}{}", c.name, if self.mixer { " (mixer)" } else { "" }))
    }
}

fn uid(cable: &Cable, mixer: bool) -> String {
    format!("busmix:{}{}", cable.id, if mixer { ":mixer" } else { "" })
}

fn sides() -> Vec<(Side, String)> {
    let cables = cables();
    let both = |(number, c): &(u32, Cable)| {
        let side = |mixer| Side { number: *number, kind: c.kind, mixer, pairs: c.pairs };
        [false, true].map(|mixer| (side(mixer), uid(c, mixer)))
    };
    cables.all.iter().flat_map(both).collect()
}

fn object(id: AudioObjectID) -> Option<Object> {
    if id == PLUG_IN {
        return Some(Object::PlugIn);
    }
    let index = id.checked_sub(2)?;
    let number = index / STRIDE;
    let state = SLOTS[number as usize % MAX].state.load(Acquire);
    if number == 0 || state >> 4 != number {
        return None;
    }
    let kind = Kind::ALL[state as usize & 3].0;
    let side = Side { number, kind, mixer: index & 2 != 0, pairs: (state >> 2 & 3) + 1 };
    match index % STRIDE {
        0 | 2 => Some(Object::Device(side)),
        1 | 3 => Some(Object::Stream(side)),
        VOLUME if side.has_volume() => Some(Object::Volume(side)),
        MUTE if side.has_volume() => Some(Object::Mute(side)),
        _ => None,
    }
}

fn device(id: AudioObjectID) -> Option<Side> {
    match object(id) {
        Some(Object::Device(side)) => Some(side),
        _ => None,
    }
}

/// Core Audio has stopped the device, so that its rate can change.
pub fn set_rate(id: AudioObjectID, rate: u64) -> bool {
    let Some(side) = device(id) else { return false };
    if let Some(rate) = RATES.into_iter().find(|r| *r as u64 == rate) {
        side.slot().rates[side.mixer as usize].store(rate, Release);
    }
    true
}

pub fn is_device(id: AudioObjectID) -> bool {
    device(id).is_some()
}
/// Whether a device records, its pairs of channels, and its cable's audio.
pub fn audio(id: AudioObjectID) -> Option<(bool, usize, &'static Ring)> {
    device(id).map(|side| (side.input(), side.pairs as usize, &side.slot().ring))
}
pub fn count_running(id: AudioObjectID, start: bool) -> bool {
    let Some(side) = device(id) else { return false };
    let count = &side.slot().running[side.mixer as usize];
    let _ = count.try_update(Relaxed, Relaxed, |n| Some(if start { n + 1 } else { n.saturating_sub(1) }));
    true
}

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    /// Nanoseconds per tick, as a fraction
    fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
}

/// Of the host's clock
fn ticks_per_second() -> f64 {
    static TICKS: AtomicU64 = AtomicU64::new(0);
    let known = TICKS.load(Relaxed);
    if known != 0 {
        return f64::from_bits(known);
    }
    let mut base = [1u32; 2];
    unsafe { mach_timebase_info(&mut base) };
    let [numerator, denominator] = base.map(f64::from);
    let ticks = 1e9 * denominator / numerator;
    TICKS.store(ticks.to_bits(), Relaxed);
    ticks
}

fn host_time() -> u64 {
    unsafe { mach_absolute_time() }
}

/// All devices share one clock, which never restarts: the two ends of a cable must agree on the time. Sample times
/// count from its start, whatever the rate.
pub fn start_clock() {
    ticks_per_second();
    let _ = CLOCK_START.compare_exchange(0, host_time(), Relaxed, Relaxed);
}

/// The last multiple of `PERIOD` that has passed: its sample time and host time. And the rate, as with another one the
/// times before mean nothing.
pub fn zero_time_stamp(id: AudioObjectID) -> Option<(f64, u64, u64)> {
    let rate = device(id)?.rate();
    let (start, ticks) = (CLOCK_START.load(Relaxed), ticks_per_second() / rate * PERIOD as f64);
    let periods = (host_time().saturating_sub(start) as f64 / ticks).floor();
    Some((periods * PERIOD as f64, start + (periods * ticks) as u64, rate as u64))
}

pub enum Value {
    Text(String),
    /// Plain data, made of elements of this size
    Bytes {
        bytes: Vec<u8>,
        element: usize,
    },
}

impl Value {
    pub fn size(&self) -> usize {
        match self {
            Value::Text(_) => size_of::<usize>(),
            Value::Bytes { bytes, .. } => bytes.len(),
        }
    }
}

pub enum Failure {
    Object,
    Property,
    Qualifier,
}

fn list<T: Copy>(items: &[T]) -> Value {
    let bytes = unsafe { std::slice::from_raw_parts(items.as_ptr().cast::<u8>(), size_of_val(items)) };
    Value::Bytes { bytes: bytes.to_vec(), element: size_of::<T>() }
}
fn one<T: Copy>(item: T) -> Value {
    list(&[item])
}
fn text(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}

/// The device that Core Audio is looking at to see if it can be the default input
static LOOKED_AT: AtomicU32 = AtomicU32::new(0);

/// Notes what Core Audio asks itself (no process does) just before it's answered. It makes no device the default whose
/// format can't be mixed, which it finds out by asking whether it can be, and then for the format. Only to that the
/// shared microphone says that it can be mixed: what comes to applications depends on what else Core Audio is told. If
/// it ever asks in another order, this microphone can't be the default, but never do applications get another's sound.
/// The questions come as messages, on any thread.
pub fn asked(object: u32, address: &AudioObjectPropertyAddress, process: libc::pid_t) -> bool {
    let Some(Object::Device(side) | Object::Stream(side)) = self::object(object) else { return false };
    if process != 0 || side.kind != Kind::Shared || side.mixer {
        return false;
    }
    let input = address.mScope == kAudioObjectPropertyScopeInput;
    match address.mSelector {
        kAudioDevicePropertyDeviceCanBeDefaultDevice if input => LOOKED_AT.store(side.device(), Relaxed),
        // it may look for the streams in between
        kAudioDevicePropertyStreams | kAudioObjectPropertyOwnedObjects => {}
        what => {
            let before = LOOKED_AT.swap(0, Relaxed);
            // macOS 27 asks for the physical one
            let format = [kAudioStreamPropertyPhysicalFormat, kAudioStreamPropertyVirtualFormat].contains(&what);
            return format && object == before + 1;
        }
    }
    false
}

/// The format for that question
pub fn mixable(value: Value) -> Value {
    let Value::Bytes { mut bytes, element } = value else { return value };
    let at = std::mem::offset_of!(AudioStreamBasicDescription, mFormatFlags);
    if let Some(flags) = bytes.get_mut(at..at + 4) {
        let now = u32::from_ne_bytes([flags[0], flags[1], flags[2], flags[3]]);
        flags.copy_from_slice(&(now & !kAudioFormatFlagIsNonMixable).to_ne_bytes());
    }
    Value::Bytes { bytes, element }
}

fn format(side: Side) -> AudioStreamBasicDescription {
    // All clients of a device get one copy of its audio, unless it says that it can't be mixed: then each asks for its
    // own. Apple doesn't document that; it's so in macOS 27.
    let each = if side.kind == Kind::Shared && !side.mixer { kAudioFormatFlagIsNonMixable } else { 0 };
    AudioStreamBasicDescription {
        mSampleRate: side.rate(),
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked | each,
        mBytesPerPacket: 8 * side.pairs,
        mFramesPerPacket: 1,
        mBytesPerFrame: 8 * side.pairs,
        mChannelsPerFrame: 2 * side.pairs,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

/// Only the mixer chooses the rate.
fn rates(rate: f64) -> AudioValueRange {
    AudioValueRange { mMinimum: rate, mMaximum: rate }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioStreamRangedDescription {
    format: AudioStreamBasicDescription,
    rates: AudioValueRange,
}

/// An `AudioChannelLayout`: left and right, and then as in films.
fn layout(pairs: u32) -> Value {
    let labels: &[AudioChannelLabel] = match pairs {
        1 => &[kAudioChannelLabel_Left, kAudioChannelLabel_Right],
        2 => &[
            kAudioChannelLabel_Left,
            kAudioChannelLabel_Right,
            kAudioChannelLabel_LeftSurround,
            kAudioChannelLabel_RightSurround,
        ],
        _ => &[
            kAudioChannelLabel_Left,
            kAudioChannelLabel_Right,
            kAudioChannelLabel_Center,
            kAudioChannelLabel_LFEScreen,
            kAudioChannelLabel_LeftSurround,
            kAudioChannelLabel_RightSurround,
            kAudioChannelLabel_RearSurroundLeft,
            kAudioChannelLabel_RearSurroundRight,
        ],
    };
    let mut words = vec![kAudioChannelLayoutTag_UseChannelDescriptions, 0, 2 * pairs];
    // each has a label, flags and three coordinates
    labels.iter().take(2 * pairs as usize).for_each(|label| words.extend([*label, 0, 0, 0, 0]));
    let Value::Bytes { bytes, .. } = list(&words) else { unreachable!("it isn't text") };
    let element = bytes.len();
    Value::Bytes { bytes, element }
}

/// `uid` is only for translating one to a device.
pub fn get(id: AudioObjectID, address: &AudioObjectPropertyAddress, uid: Option<&str>) -> Result<Value, Failure> {
    let object = object(id).ok_or(Failure::Object)?;
    let selector = address.mSelector;
    match (selector, object) {
        (kAudioObjectPropertyManufacturer, _) => return Ok(text("Busmix")),
        // the selector, and the types of its data and its qualifier
        (kAudioObjectPropertyCustomPropertyInfoList, Object::PlugIn) => return Ok(one([LIST, CF_STRING, 0])),
        (kAudioObjectPropertyCustomPropertyInfoList, _) => return Ok(list::<[u32; 3]>(&[])),
        _ => {}
    }
    match object {
        Object::PlugIn => plug_in(selector, uid),
        Object::Device(side) => device_property(side, address),
        Object::Stream(side) => stream(side, selector),
        Object::Volume(side) => volume(side, selector),
        Object::Mute(side) => mute(side, selector),
    }
}

fn plug_in(selector: u32, uid: Option<&str>) -> Result<Value, Failure> {
    let devices = || list(&sides().iter().map(|(s, _)| s.device()).collect::<Vec<_>>());
    Ok(match selector {
        kAudioObjectPropertyBaseClass => one(kAudioObjectClassID),
        kAudioObjectPropertyClass => one(kAudioPlugInClassID),
        kAudioObjectPropertyOwner => one(kAudioObjectUnknown),
        kAudioObjectPropertyName => text("Busmix"),
        LIST => text(list_text()),
        kAudioObjectPropertyOwnedObjects | kAudioPlugInPropertyDeviceList => devices(),
        kAudioPlugInPropertyBoxList | kAudioPlugInPropertyClockDeviceList => list::<AudioObjectID>(&[]),
        kAudioPlugInPropertyResourceBundle => text(""),
        kAudioPlugInPropertyTranslateUIDToDevice => {
            let uid = uid.ok_or(Failure::Qualifier)?;
            one(sides().iter().find(|(_, u)| u == uid).map_or(kAudioObjectUnknown, |(s, _)| s.device()))
        }
        _ => return Err(Failure::Property),
    })
}

fn device_property(side: Side, address: &AudioObjectPropertyAddress) -> Result<Value, Failure> {
    // the scope whose stream this device has, or the global one
    let ours = address.mScope == kAudioObjectPropertyScopeGlobal
        || address.mScope
            == if side.input() { kAudioObjectPropertyScopeInput } else { kAudioObjectPropertyScopeOutput };
    let streams: &[u32] = if ours { &[side.device() + 1] } else { &[] };
    let controls = side.controls();
    Ok(match address.mSelector {
        kAudioObjectPropertyBaseClass => one(kAudioObjectClassID),
        kAudioObjectPropertyClass => one(kAudioDeviceClassID),
        kAudioObjectPropertyOwner => one(PLUG_IN),
        kAudioObjectPropertyName => text(side.name()?),
        kAudioObjectPropertyElementName if address.mElement != MAIN => text(match (side.pairs, address.mElement) {
            (1, 1) => "Left".into(),
            (1, _) => "Right".into(),
            (_, n) => n.to_string(),
        }),
        kAudioObjectPropertyOwnedObjects => list(&[streams, if ours { &controls } else { &[] }].concat()),
        kAudioDevicePropertyStreams => list(streams),
        kAudioObjectPropertyControlList => list(&controls),
        kAudioDevicePropertyDeviceUID => text(side.uid()?),
        kAudioDevicePropertyModelUID => text("busmix:cable"),
        kAudioDevicePropertyTransportType => one(kAudioDeviceTransportTypeVirtual),
        kAudioDevicePropertyRelatedDevices => list(&[side.device()]),
        // the same for all our devices: they run on one clock
        kAudioDevicePropertyClockDomain => one(0x6275_736d_u32),
        kAudioDevicePropertyDeviceIsAlive => one(1u32),
        kAudioDevicePropertyDeviceIsRunning => one((side.slot().running[side.mixer as usize].load(Relaxed) > 0) as u32),
        kAudioDevicePropertyDeviceCanBeDefaultDevice => one((ours && !side.mixer && side.kind != Kind::Hidden) as u32),
        kAudioDevicePropertyDeviceCanBeDefaultSystemDevice => one((ours && !side.mixer && !side.input()) as u32),
        kAudioDevicePropertyLatency | kAudioDevicePropertySafetyOffset => one(0u32),
        kAudioDevicePropertyNominalSampleRate => one(side.rate()),
        kAudioDevicePropertyAvailableNominalSampleRates => one(rates(side.rate())),
        kAudioDevicePropertyIsHidden => one((side.mixer || side.kind == Kind::Hidden) as u32),
        kAudioDevicePropertyPreferredChannelsForStereo => one([1u32, 2]),
        kAudioDevicePropertyPreferredChannelLayout => layout(side.pairs),
        kAudioDevicePropertyZeroTimeStampPeriod => one(PERIOD),
        kAudioDevicePropertyClockIsStable => one(1u32),
        _ => return Err(Failure::Property),
    })
}

fn stream(side: Side, selector: u32) -> Result<Value, Failure> {
    Ok(match selector {
        kAudioObjectPropertyBaseClass => one(kAudioObjectClassID),
        kAudioObjectPropertyClass => one(kAudioStreamClassID),
        kAudioObjectPropertyOwner => one(side.device()),
        kAudioObjectPropertyOwnedObjects => list::<AudioObjectID>(&[]),
        kAudioObjectPropertyName => text(side.name()?),
        kAudioStreamPropertyIsActive => one(1u32),
        kAudioStreamPropertyDirection => one(side.input() as u32),
        kAudioStreamPropertyTerminalType => one(match (side.mixer, side.input()) {
            (true, _) => kAudioStreamTerminalTypeLine,
            (false, true) => kAudioStreamTerminalTypeMicrophone,
            (false, false) => kAudioStreamTerminalTypeSpeaker,
        }),
        kAudioStreamPropertyStartingChannel => one(1u32),
        kAudioDevicePropertyLatency => one(0u32),
        kAudioStreamPropertyVirtualFormat | kAudioStreamPropertyPhysicalFormat => one(format(side)),
        kAudioStreamPropertyAvailableVirtualFormats | kAudioStreamPropertyAvailablePhysicalFormats => {
            one(AudioStreamRangedDescription { format: format(side), rates: rates(side.rate()) })
        }
        _ => return Err(Failure::Property),
    })
}

/// The quietest a volume gets, in dB, which is where faders end
const QUIETEST: f32 = -60.0;

/// The system's volume, from 0 to 1, has finer steps where it's loud.
fn decibels(scalar: f32) -> f32 {
    QUIETEST * (1.0 - scalar.clamp(0.0, 1.0).sqrt())
}
fn scalar(decibels: f32) -> f32 {
    (1.0 - decibels.clamp(QUIETEST, 0.0) / QUIETEST).powi(2)
}

fn control(side: Side, selector: u32, class: u32, base: u32) -> Result<Value, Failure> {
    Ok(match selector {
        kAudioObjectPropertyBaseClass => one(base),
        kAudioObjectPropertyClass => one(class),
        kAudioObjectPropertyOwner => one(side.device()),
        kAudioObjectPropertyOwnedObjects => list::<AudioObjectID>(&[]),
        kAudioControlPropertyScope => one(kAudioObjectPropertyScopeOutput),
        kAudioControlPropertyElement => one(MAIN),
        _ => return Err(Failure::Property),
    })
}

fn volume(side: Side, selector: u32) -> Result<Value, Failure> {
    let now = f32::from_bits(side.slot().volume.load(Acquire));
    Ok(match selector {
        kAudioLevelControlPropertyScalarValue => one(scalar(now)),
        kAudioLevelControlPropertyDecibelValue => one(now),
        kAudioLevelControlPropertyDecibelRange => one(AudioValueRange { mMinimum: QUIETEST as f64, mMaximum: 0.0 }),
        // `converted` has the answers
        kAudioLevelControlPropertyConvertScalarToDecibels | kAudioLevelControlPropertyConvertDecibelsToScalar => {
            one(0f32)
        }
        _ => return control(side, selector, kAudioVolumeControlClassID, kAudioLevelControlClassID),
    })
}

fn mute(side: Side, selector: u32) -> Result<Value, Failure> {
    Ok(match selector {
        kAudioBooleanControlPropertyValue => one(side.slot().muted.load(Acquire) as u32),
        _ => return control(side, selector, kAudioMuteControlClassID, kAudioBooleanControlClassID),
    })
}

/// For the two properties that turn what's asked with them into something else
pub fn converted(id: AudioObjectID, selector: u32, from: impl FnOnce() -> f32) -> Option<Value> {
    let Some(Object::Volume(_)) = object(id) else { return None };
    match selector {
        kAudioLevelControlPropertyConvertScalarToDecibels => Some(one(decibels(from()))),
        kAudioLevelControlPropertyConvertDecibelsToScalar => Some(one(scalar(from()))),
        _ => None,
    }
}

/// Sets a volume or mute to four bytes. None if it isn't one of those, otherwise what has changed.
pub fn set_control(id: AudioObjectID, selector: u32, to: [u8; 4]) -> Option<&'static [u32]> {
    let changed = match (object(id)?, selector) {
        (Object::Volume(side), kAudioLevelControlPropertyScalarValue | kAudioLevelControlPropertyDecibelValue) => {
            let to = f32::from_ne_bytes(to);
            let to = if selector == kAudioLevelControlPropertyScalarValue { decibels(to) } else { to };
            let to = if to.is_nan() { QUIETEST } else { to.clamp(QUIETEST, 0.0) };
            side.slot().volume.swap(to.to_bits(), AcqRel) != to.to_bits()
        }
        (Object::Mute(side), kAudioBooleanControlPropertyValue) => {
            let to = u32::from_ne_bytes(to) != 0;
            side.slot().muted.swap(to, AcqRel) != to
        }
        _ => return None,
    };
    Some(match selector {
        _ if !changed => &[],
        kAudioBooleanControlPropertyValue => &[kAudioBooleanControlPropertyValue],
        _ => &[kAudioLevelControlPropertyScalarValue, kAudioLevelControlPropertyDecibelValue],
    })
}

pub fn settable(selector: u32) -> bool {
    matches!(
        selector,
        LIST | kAudioDevicePropertyNominalSampleRate
            | kAudioStreamPropertyVirtualFormat
            | kAudioStreamPropertyPhysicalFormat
            | kAudioStreamPropertyIsActive
            | kAudioLevelControlPropertyScalarValue
            | kAudioLevelControlPropertyDecibelValue
            | kAudioBooleanControlPropertyValue
    )
}

pub fn accepts(selector: u32, current: &[u8], wanted: &[u8]) -> bool {
    // a client may stop using a stream; that's its own business
    selector == kAudioStreamPropertyIsActive || current == wanted
}

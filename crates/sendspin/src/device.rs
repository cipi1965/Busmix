//! One device that servers on the network see, from its announcement to who may use it.

use crate::connection;
use crate::keys::{Paired, Secrets};
use crate::timeline::{RATE, Timeline};
use busmix_engine::Frame;
use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use std::collections::VecDeque;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const SERVICE: &str = "_sendspin._tcp.local.";
pub(crate) const PATH: &str = "/sendspin";
/// The usual one. Others follow if it's taken, as each strip needs its own.
const PORT: u16 = 8928;
const PORTS: u16 = 64;
const IDLE: Duration = Duration::from_millis(50);
const RETRY: Duration = Duration::from_secs(1);
/// Connections at a time, most of which wait for their server to say what it wants
const CONNECTIONS: usize = 6;
/// Sound that waits to be sent. More means that the network stands still, and then it's too old.
const BEHIND: usize = RATE as usize / 4;
/// Without sound for this long, a source has nothing to offer
const QUIET: Duration = Duration::from_secs(10);

/// What a device does
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Plays what a server sends
    Player,
    /// Sends sound to a server
    Source,
}

/// 0 to 100, as loud as it seems
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Volume {
    pub percent: u32,
    pub muted: bool,
}

impl Volume {
    /// What the sound is multiplied by at a volume
    pub fn gain(percent: u32) -> f32 {
        (percent as f32 / 100.0).powf(1.5)
    }
    pub fn percent(gain: f32) -> u32 {
        (gain.max(0.0).powf(1.0 / 1.5) * 100.0).round().min(100.0) as u32
    }
}

/// What a device needs from the rest of the program. It's asked from the device's own threads.
pub trait Host: Send + Sync {
    fn volume(&self) -> Volume;
    fn set_volume(&self, percent: u32);
    fn set_muted(&self, muted: bool);
    /// The secrets have changed.
    fn save(&self, secrets: &Secrets);
}

/// Where a device can be found
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Only from this computer and without an announcement, for tests
    pub hidden: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// Why no server can find it
    pub problem: Option<String>,
    /// What the server that's using it calls itself
    pub server: Option<String>,
    /// Sound comes from the server or goes there
    pub streaming: bool,
    /// Of what comes: the rate, bits and channels
    pub format: [u32; 3],
    /// Times sound was missing or came too late
    pub missing: u64,
    pub paired: Vec<Paired>,
    /// To pair a server with it
    pub code: String,
    pub port: u16,
    /// Why the last connection ended
    pub ended: String,
}

/// Who's using the device now
#[derive(Clone, Debug)]
pub(crate) struct Admitted {
    pub connection: u64,
    pub server: String,
    pub rank: Rank,
    /// It's being paired just now
    pub attempt: bool,
}

/// What a server wants with a device, the least important first
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Rank {
    #[default]
    Nothing,
    Pairing,
    Playback,
}

/// The sound of a source on its way
#[derive(Default)]
pub(crate) struct Outgoing {
    /// A server wants it
    pub wanted: bool,
    /// With when its first frame was heard, in nanoseconds
    pub blocks: VecDeque<(u64, Vec<Frame>)>,
    waiting: usize,
    heard: Option<Instant>,
}

impl Outgoing {
    pub fn has_sound(&self) -> bool {
        self.heard.is_some_and(|t| t.elapsed() < QUIET)
    }
    pub fn set_wanted(&mut self, wanted: bool) {
        self.wanted = wanted;
        self.blocks.clear();
        self.waiting = 0;
    }
    pub fn take(&mut self) -> Vec<(u64, Vec<Frame>)> {
        self.waiting = 0;
        self.blocks.drain(..).collect()
    }
}

pub(crate) struct Shared {
    pub role: Role,
    pub host: Arc<dyn Host>,
    pub name: Mutex<String>,
    pub secrets: Mutex<Secrets>,
    pub timeline: Mutex<Timeline>,
    pub outgoing: Mutex<Outgoing>,
    pub status: Mutex<Status>,
    pub admitted: Mutex<Option<Admitted>>,
    /// Goes up when servers have to connect again
    pub version: AtomicU64,
    pub stop: AtomicBool,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    /// Changes the secrets, and keeps them.
    pub fn change<T>(&self, change: impl FnOnce(&mut Secrets) -> T) -> T {
        let mut secrets = lock(&self.secrets);
        let before = secrets.clone();
        let done = change(&mut secrets);
        if *secrets != before {
            self.host.save(&secrets);
        }
        done
    }

    /// Whether a connection may do what its server wants now. If so, another one that's in its way has to go.
    pub fn admit(&self, new: Admitted) -> bool {
        let last = lock(&self.secrets).last.clone();
        let mut admitted = lock(&self.admitted);
        let wins = admitted.as_ref().is_none_or(|old| {
            let wins = match (new.rank, old.rank) {
                (Rank::Nothing, Rank::Nothing) => new.server == last,
                (new, old) => new >= old,
            };
            old.connection == new.connection || old.server == new.server || wins && !old.attempt
        });
        if wins {
            *admitted = Some(new);
        }
        wins
    }
    pub fn is_admitted(&self, connection: u64) -> bool {
        lock(&self.admitted).as_ref().is_some_and(|a| a.connection == connection)
    }
}

/// The sound of a device, for the audio threads. It stays the same whatever servers do.
#[derive(Clone)]
pub struct Sound(Arc<Shared>);

impl Sound {
    /// A player's next block follows no other.
    pub fn begin(&self) {
        lock(&self.0.timeline).begin();
    }
    /// When a player's next block, with so many frames, has to leave, in nanoseconds: what leaves then is heard `latency`
    /// later. `last` is what this was for the block before.
    pub fn when(&self, frames: usize, last: f64, latency: f64) -> f64 {
        lock(&self.0.timeline).when(frames, last, latency)
    }
    /// Fills a player's next block.
    pub fn play(&self, out: &mut [Frame]) {
        lock(&self.0.timeline).play(out);
    }
    /// Takes a source's next block, whose first frame is from a time in nanoseconds.
    pub fn send(&self, frames: &[Frame], at_ns: u64) {
        let mut outgoing = lock(&self.0.outgoing);
        if frames.iter().any(|f| *f != [0.0; 2]) {
            outgoing.heard = Some(Instant::now());
        }
        if outgoing.wanted {
            if outgoing.waiting + frames.len() > BEHIND {
                outgoing.set_wanted(true);
            }
            outgoing.waiting += frames.len();
            outgoing.blocks.push_back((at_ns, frames.to_vec()));
        }
    }
}

/// Goes away for servers when it's dropped.
pub struct Device {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Device {
    pub fn start(role: Role, name: &str, secrets: Secrets, host: Arc<dyn Host>, options: Options) -> Self {
        let mut timeline = Timeline::default();
        timeline.delay = secrets.delay;
        let shared = Arc::new(Shared {
            role,
            host,
            name: Mutex::new(short(name)),
            secrets: Mutex::new(secrets),
            timeline: Mutex::new(timeline),
            outgoing: Mutex::default(),
            status: Mutex::default(),
            admitted: Mutex::default(),
            version: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        });
        let thread = std::thread::Builder::new().name("sendspin".into()).spawn({
            let shared = shared.clone();
            move || run(&shared, options)
        });
        let thread = thread.map_err(|e| lock(&shared.status).problem = Some(e.to_string())).ok();
        Self { shared, thread }
    }

    pub fn sound(&self) -> Sound {
        Sound(self.shared.clone())
    }
    pub fn status(&self) -> Status {
        let (code, paired) = {
            let secrets = lock(&self.shared.secrets);
            (secrets.code(), secrets.paired.clone())
        };
        let missing = lock(&self.shared.timeline).missing;
        Status { code, paired, missing, ..lock(&self.shared.status).clone() }
    }
    /// Servers have to connect again to see it.
    pub fn set_name(&self, name: &str) {
        let name = short(name);
        let old = std::mem::replace(&mut *lock(&self.shared.name), name.clone());
        if old != name {
            self.shared.version.fetch_add(1, SeqCst);
        }
    }
    /// Makes the last code useless. Whoever is paired stays so.
    pub fn new_code(&self) {
        self.shared.change(Secrets::new_code);
    }
    /// A server can't use the device any more, until it's paired again.
    pub fn forget(&self, server: &str) {
        self.shared.change(|s| s.paired.retain(|p| p.server != server));
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.shared.stop.store(true, SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// At most 64 bytes, as the protocol wants it
pub(crate) fn short(name: &str) -> String {
    let clean = name.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut length = 0;
    clean
        .take_while(|c| {
            length += c.len_utf8();
            length <= 64
        })
        .collect()
}

/// All devices of the program are announced by the same one.
fn announcer() -> Result<Arc<ServiceDaemon>, String> {
    static ALL: Mutex<Weak<ServiceDaemon>> = Mutex::new(Weak::new());
    let mut all = lock(&ALL);
    if let Some(daemon) = all.upgrade() {
        return Ok(daemon);
    }
    let daemon = ServiceDaemon::new().map_err(|e| e.to_string())?;
    // servers have to come from elsewhere, and the listener has no IPv6
    for not in [IfKind::IPv6, IfKind::LoopbackV4] {
        daemon.disable_interface(not).map_err(|e| e.to_string())?;
    }
    let daemon = Arc::new(daemon);
    *all = Arc::downgrade(&daemon);
    Ok(daemon)
}

/// How servers find a device
fn service(name: &str, id: &str, port: u16) -> Result<ServiceInfo, String> {
    // names in the network are unique, those of strips needn't be; and one has at most 63 bytes
    let id: String = id.bytes().take(6).map(|b| format!("{b:02x}")).collect();
    let host = format!("busmix-{id}.local.");
    let properties = [("path", PATH), ("name", name)];
    let service = ServiceInfo::new(SERVICE, &format!("busmix-{id}"), &host, "", port, &properties[..]);
    Ok(service.map_err(|e| e.to_string())?.enable_addr_auto())
}

struct Announced(Arc<ServiceDaemon>, String);

impl Announced {
    fn new(shared: &Shared, port: u16) -> Result<Self, String> {
        let daemon = announcer()?;
        let (name, id) = (lock(&shared.name).clone(), lock(&shared.secrets).id());
        let service = service(&name, &id, port)?;
        let full = service.get_fullname().to_owned();
        daemon.register(service).map_err(|e| e.to_string())?;
        Ok(Self(daemon, full))
    }
}

impl Drop for Announced {
    fn drop(&mut self) {
        if let Ok(done) = self.0.unregister(&self.1) {
            let _ = done.recv_timeout(Duration::from_millis(500));
        }
        if Arc::strong_count(&self.0) == 1 {
            let _ = self.0.shutdown();
        }
    }
}

fn open(options: Options) -> Result<(TcpListener, u16), String> {
    let address = if options.hidden { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
    let ports = if options.hidden { 0..1 } else { PORT..PORT + PORTS };
    let mut opened = Err("there is no free port".into());
    for port in ports {
        opened = TcpListener::bind((address, port)).map_err(|e| e.to_string());
        if opened.is_ok() {
            break;
        }
    }
    let listener = opened?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    Ok((listener, port))
}

fn run(shared: &Arc<Shared>, options: Options) {
    let mut connections: Vec<JoinHandle<()>> = vec![];
    let mut number = 0;
    let mut listener = None;
    // with the version it's for
    let mut announced: Option<(u64, Announced)> = None;
    let mut retry = Instant::now();
    while !shared.stop.load(SeqCst) {
        let version = shared.version.load(SeqCst);
        if Instant::now() >= retry {
            retry = Instant::now() + RETRY;
            let mut open = || {
                let (_, port) = match &listener {
                    Some(l) => l,
                    None => listener.insert(open(options)?),
                };
                if !options.hidden && announced.as_ref().is_none_or(|a| a.0 != version) {
                    // the old name goes first
                    announced = None;
                    announced = Some((version, Announced::new(shared, *port)?));
                }
                Ok(*port)
            };
            let opened = open();
            let mut status = lock(&shared.status);
            status.port = *opened.as_ref().unwrap_or(&0);
            status.problem = opened.err();
        }
        connections.retain(|c| !c.is_finished());
        match listener.as_ref().map(|(l, _)| l.accept()) {
            Some(Ok((stream, _))) => {
                if connections.len() < CONNECTIONS {
                    number += 1;
                    let shared = shared.clone();
                    let thread = std::thread::Builder::new().name("sendspin".into());
                    connections.extend(thread.spawn(move || connection::run(&shared, stream, number, version)).ok());
                }
            }
            _ => std::thread::sleep(IDLE),
        }
    }
    drop(announced);
    for connection in connections {
        let _ = connection.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_stay_what_they_were() {
        for percent in 0..=100 {
            assert_eq!(Volume::percent(Volume::gain(percent)), percent);
        }
        assert_eq!(Volume::percent(4.0), 100);
    }

    #[test]
    fn servers_can_find_it() {
        // only within this computer
        let daemon = || {
            let daemon = ServiceDaemon::new().unwrap();
            daemon.disable_interface(IfKind::All).unwrap();
            daemon.enable_interface(IfKind::LoopbackV4).unwrap();
            daemon
        };
        let (device, server) = (daemon(), daemon());
        device.register(service("Living room", &Secrets::new().id(), 8930).unwrap()).unwrap();
        let events = server.browse(SERVICE).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        let found = loop {
            if let mdns_sd::ServiceEvent::ServiceResolved(found) = events.recv_deadline(until).expect("it's found") {
                break found;
            }
        };
        assert_eq!((found.get_port(), found.get_property_val_str("path")), (8930, Some(PATH)));
        assert_eq!(found.get_property_val_str("name"), Some("Living room"));
        let _ = (device.shutdown(), server.shutdown());
    }

    #[test]
    fn who_may_use_it_is_decided_as_specified() {
        struct Nobody;
        impl Host for Nobody {
            fn volume(&self) -> Volume {
                Volume::default()
            }
            fn set_volume(&self, _: u32) {}
            fn set_muted(&self, _: bool) {}
            fn save(&self, _: &Secrets) {}
        }
        let device = Device::start(Role::Player, "", Secrets::new(), Arc::new(Nobody), Options { hidden: true });
        let shared = &device.shared;
        let admit = |connection, server: &str, rank, attempt| {
            shared.admit(Admitted { connection, server: server.into(), rank, attempt })
        };
        lock(&shared.secrets).last = "c".into();
        assert!(admit(1, "a", Rank::Nothing, false));
        assert!(!admit(2, "b", Rank::Nothing, false) && admit(3, "c", Rank::Nothing, false));
        assert!(shared.is_admitted(3) && !shared.is_admitted(1));
        // the same server again, and whoever wants more
        assert!(admit(4, "c", Rank::Nothing, false) && admit(5, "a", Rank::Pairing, false));
        assert!(!admit(6, "c", Rank::Nothing, false) && admit(7, "b", Rank::Playback, false));
        assert!(!admit(8, "a", Rank::Pairing, true) && admit(9, "a", Rank::Playback, false));
        // nobody interrupts a pairing, except its own server
        assert!(admit(9, "a", Rank::Pairing, true));
        assert!(!admit(10, "b", Rank::Playback, false) && admit(11, "a", Rank::Nothing, false));
    }

    #[test]
    fn names_are_short_enough() {
        assert_eq!(short("Living\nroom"), "Living room");
        assert_eq!(short(&"é".repeat(40)).len(), 64);
    }
}

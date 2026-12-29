//! Strips as Sendspin devices, which servers like Music Assistant play to or record from.

use crate::session::lock;
use crate::stream::{Activity, Backend, InputFn, OutputFn, Shape, Stream};
use crate::{Result, clock, files, platform};
use busmix_engine::{Controls, Frame, Level, now_ns};
use busmix_sendspin::{Device, Host, Options, RATE, Role, Secrets, Sound, Status, Volume};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const FILE: &str = "sendspin.toml";
/// Frames in a block
const BLOCK: usize = RATE as usize / 100;
const BLOCK_NS: u64 = 10_000_000;
/// The quietest a server can make it without closing it
const QUIETEST_DB: f32 = Level::MIN_DB + 0.1;

/// Changes the secrets of all strips, by the strips' IDs. They aren't in the setup, as that may be given to others.
fn change<T>(change: impl FnOnce(&mut BTreeMap<String, Secrets>) -> T) -> Result<T> {
    static FILE_USED: Mutex<()> = Mutex::new(());
    let _used = lock(&FILE_USED);
    let path = files::folder()?.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        text => text.map_err(|e| format!("{}: {e}", path.display()))?,
    };
    // its own message would show the secrets
    let mut all = toml::from_str(&text).map_err(|_| format!("{} is damaged", path.display()))?;
    let before = BTreeMap::clone(&all);
    let done = change(&mut all);
    if all != before {
        files::write_private(&path, &toml::to_string(&all).map_err(|e| e.to_string())?)?;
    }
    Ok(done)
}

/// How loud a source is, as servers say it
pub fn volume(level: &Level) -> u32 {
    let db = level.db();
    Volume::percent(if db <= Level::MIN_DB { 0.0 } else { 10f32.powf(db / 20.0) })
}

/// What a device has to do with its strip.
struct Strip {
    id: String,
    controls: Arc<Controls>,
    /// The place of a player's source, whose level is the server's volume
    source: AtomicUsize,
    /// Why the secrets weren't kept
    problem: Mutex<Option<String>>,
}

impl Strip {
    fn level(&self) -> Option<&Level> {
        self.controls.sources.get(self.source.load(Relaxed))
    }
}

impl Host for Strip {
    fn volume(&self) -> Volume {
        let Some(level) = self.level() else { return Volume { percent: 100, muted: false } };
        Volume { percent: volume(level), muted: level.mute.load(Relaxed) }
    }
    fn set_volume(&self, percent: u32) {
        let db = if percent == 0 { Level::MIN_DB } else { 20.0 * Volume::gain(percent).log10() };
        self.level().iter().for_each(|l| l.set_db(if percent == 0 { db } else { db.max(QUIETEST_DB) }));
    }
    fn set_muted(&self, muted: bool) {
        self.level().iter().for_each(|l| l.mute.store(muted, Relaxed));
    }
    fn save(&self, secrets: &Secrets) {
        let kept = change(|all| all.insert(self.id.clone(), secrets.clone()));
        *lock(&self.problem) = kept.err();
    }
}

/// A strip that's a device
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Wanted {
    pub id: String,
    pub name: String,
    pub role: Role,
    /// Of a player
    pub source: usize,
}

struct Entry {
    role: Role,
    strip: Arc<Strip>,
    device: Device,
}

/// All devices, by their strips' IDs. They stay while streams are opened again, so that servers don't notice.
pub(crate) struct Devices {
    controls: Arc<Controls>,
    options: Options,
    all: Mutex<BTreeMap<String, Entry>>,
    /// Why there are none for those that aren't in `all`
    problem: Mutex<Option<String>>,
}

impl Devices {
    /// Hidden ones can only be found from this computer, by whoever knows the port.
    pub fn new(controls: Arc<Controls>, hidden: bool) -> Self {
        Self { controls, options: Options { hidden }, all: Mutex::default(), problem: Mutex::default() }
    }

    /// Those that aren't wanted any more are forgotten, with whoever is paired with them.
    pub fn set(&self, wanted: &[Wanted]) {
        let stays = |id: &str, role: Role| wanted.iter().any(|w| w.id == id && w.role == role);
        let gone = {
            let mut all = lock(&self.all);
            let ids: Vec<_> = all.iter().filter(|(id, e)| !stays(id, e.role)).map(|(id, _)| id.clone()).collect();
            ids.into_iter().filter_map(|id| all.remove_entry(&id)).collect::<Vec<_>>()
        };
        for (id, entry) in gone {
            // it may keep something until then
            drop(entry);
            let _ = change(|all| all.remove(&id));
        }
        let mut problem = None;
        for w in wanted {
            let mut all = lock(&self.all);
            if let Some(entry) = all.get(&w.id) {
                entry.strip.source.store(w.source, Relaxed);
                entry.device.set_name(&w.name);
                continue;
            }
            match change(|all| all.entry(w.id.clone()).or_insert_with(Secrets::new).clone()) {
                Ok(secrets) => {
                    let strip = Arc::new(Strip {
                        id: w.id.clone(),
                        controls: self.controls.clone(),
                        source: AtomicUsize::new(w.source),
                        problem: Mutex::default(),
                    });
                    let device = Device::start(w.role, &w.name, secrets, strip.clone(), self.options);
                    all.insert(w.id.clone(), Entry { role: w.role, strip, device });
                }
                Err(e) => problem = Some(e),
            }
        }
        *lock(&self.problem) = problem;
    }

    /// Says goodbye to all servers. Whoever is paired stays so.
    pub fn close(&self) {
        let all = std::mem::take(&mut *lock(&self.all));
        std::thread::scope(|s| all.into_values().for_each(|e| drop(s.spawn(move || drop(e)))));
    }

    pub fn status(&self, id: &str) -> Status {
        match lock(&self.all).get(id) {
            Some(entry) => {
                let mut status = entry.device.status();
                status.problem = status.problem.or(lock(&entry.strip.problem).clone());
                status
            }
            None => Status { problem: lock(&self.problem).clone(), ..Default::default() },
        }
    }
    pub fn new_code(&self, id: &str) {
        lock(&self.all).get(id).iter().for_each(|e| e.device.new_code());
    }
    pub fn forget(&self, id: &str, server: &str) {
        lock(&self.all).get(id).iter().for_each(|e| e.device.forget(server));
    }
    pub fn sound(&self, id: &str) -> Result<Sound> {
        let there = lock(&self.all).get(id).map(|e| e.device.sound());
        there.ok_or_else(|| lock(&self.problem).clone().unwrap_or("not started yet".into()))
    }
}

struct Running(Arc<AtomicBool>, Option<JoinHandle<()>>);

impl Backend for Running {
    fn failure(&mut self) -> Option<String> {
        None
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
        if let Some(t) = self.1.take() {
            let _ = t.join();
        }
    }
}

fn stream(activity: Arc<Activity>, run: impl FnOnce(&AtomicBool) + Send + 'static) -> Result<Stream> {
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let thread = std::thread::Builder::new().name("sendspin sound".into()).spawn(move || run(&stopped));
    let thread = thread.map_err(|e| e.to_string())?;
    Ok(Stream::new(Shape::new(RATE, 2), activity, Box::new(Running(stop, Some(thread)))))
}

/// What a server plays. `latency` is how long after a block leaves here its end is heard, in nanoseconds: that's what
/// keeps it in step with other speakers. Until it's known, there is silence.
pub(crate) fn player(
    sound: Sound,
    latency: impl Fn() -> Option<f64> + Send + 'static,
    make: impl FnOnce(Shape) -> InputFn,
) -> Result<Stream> {
    let activity = Arc::new(Activity::default());
    let mut send = make(Shape::new(RATE, 2));
    stream(activity.clone(), move |stop| {
        platform::audio_thread(BLOCK_NS);
        let mut block = [[0.0; 2]; BLOCK];
        let mut last = now_ns() as f64;
        while !stop.load(Relaxed) {
            // after the computer slept, don't make up for all of it
            let from = last.max(now_ns() as f64 - 1e8);
            let latency = latency();
            last = latency.map_or(from + BLOCK_NS as f64, |l| sound.when(BLOCK, from, l));
            let wait = last - now_ns() as f64;
            if wait > 0.0 {
                platform::sleep(Duration::from_nanos(wait as u64));
            }
            if latency.is_some() {
                sound.play(&mut block);
            } else {
                block.fill([0.0; 2]);
                sound.begin();
            }
            activity.input(&block, 1);
            send(&block, last as u64);
        }
    })
}

/// When a source's block is from. They follow one another exactly, whenever the thread wakes up: it makes up for being
/// late, except after the computer slept.
fn follow(last: Option<u64>, now: u64) -> u64 {
    last.map(|last| last + BLOCK_NS).filter(|at| now.abs_diff(*at) <= 20 * BLOCK_NS).unwrap_or(now)
}

/// Gives servers what `make` fills.
pub(crate) fn source(sound: Sound, make: impl FnOnce(Shape) -> OutputFn) -> Result<Stream> {
    let activity = Arc::new(Activity::default());
    let mut fill = make(Shape::new(RATE, 2));
    stream(activity.clone(), move |stop| {
        let mut block: [Frame; BLOCK] = [[0.0; 2]; BLOCK];
        let mut last = None;
        clock::every_block(BLOCK, RATE, stop, |now| {
            let at = follow(last, now);
            last = Some(at);
            fill(&mut block, now);
            activity.output(BLOCK);
            sound.send(&block, at);
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sources_blocks_follow_one_another() {
        // the clock may have started only just now
        assert_eq!(follow(None, 31_000_000), 31_000_000);
        assert_eq!(follow(Some(31_000_000), 41_400_000), 41_000_000);
        // late by 80 ms, which it makes up for
        let late = (0..8).fold(41_000_000, |last, _| follow(Some(last), 131_000_000));
        assert_eq!(late, 121_000_000);
        assert_eq!(follow(Some(late), 5_000_000_000), 5_000_000_000);
    }

    #[test]
    fn a_servers_volume_is_the_sources_level() {
        let controls = Arc::new(Controls::default());
        let source = AtomicUsize::new(3);
        let strip = Strip { id: "a".into(), controls: controls.clone(), source, problem: Mutex::default() };
        assert_eq!(strip.volume(), Volume { percent: 100, muted: false });
        for percent in 0..=100 {
            strip.set_volume(percent);
            assert_eq!(strip.volume().percent, percent);
        }
        strip.set_volume(50);
        assert!((controls.sources[3].db() + 9.03).abs() < 0.01, "{}", controls.sources[3].db());
        assert_eq!(controls.sources[2].db(), 0.0);
        strip.set_muted(true);
        assert!(controls.sources[3].mute.load(Relaxed) && strip.volume().muted);
        // louder than a server knows
        controls.sources[3].set_db(6.0);
        assert_eq!(strip.volume().percent, 100);
    }
}

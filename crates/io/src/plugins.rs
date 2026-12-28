//! Keeps the program running that has the plugins, and gives each strip's sound to it.

use crate::catalog::{Catalog, helper};
use crate::config;
use crate::session::{Layout, Shared, lock};
use crate::{Result, Sound};
use busmix_engine::{INPUTS, Insert};
use busmix_plugin_link::{FromHelper, Kind, Lane, LaneStats, Memory, Signal, ToHelper, receive, send};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::Arc;
use std::sync::atomic::Ordering::*;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

const CHECK: Duration = Duration::from_millis(250);
/// A plugin that takes this long for a block doesn't come back
const HANGS: Duration = Duration::from_millis(1500);
/// To start. Some ask for a licence first.
const LOADS: Duration = Duration::from_secs(60);
/// After this many times in `LATELY`, a plugin isn't started again by itself.
const TRIES: usize = 3;
const LATELY: Duration = Duration::from_secs(600);

/// A strip, by its place in [`crate::engine::Controls`]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Strip {
    Input(usize),
    Bus(usize),
}

impl Strip {
    pub(crate) fn lane(self) -> usize {
        match self {
            Strip::Input(i) => i,
            Strip::Bus(b) => INPUTS + b,
        }
    }
}

/// A plugin on a strip. `key` is its own, and never used again.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginPlace {
    pub key: u64,
    pub kind: Kind,
    pub id: String,
    pub name: String,
    pub maker: String,
    pub on: bool,
}

impl PluginPlace {
    pub(crate) fn new(key: u64, plugin: &config::Plugin) -> Self {
        let config::Plugin { kind, id, name, maker, on, .. } = plugin.clone();
        Self { key, kind, id, name, maker, on }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Condition {
    #[default]
    Starting,
    Works,
    /// It stopped working, and is started again.
    Again,
    /// It stopped working too often. Only [`crate::Session::retry_plugin`] starts it again.
    GaveUp,
    /// It isn't on this computer.
    Missing,
    Failed(String),
}

impl Condition {
    pub fn is_problem(&self) -> bool {
        !matches!(self, Condition::Starting | Condition::Works)
    }
}

/// How plugins are doing.
#[derive(Clone, Debug, Default)]
pub struct PluginStatus {
    /// By key
    pub plugins: HashMap<u64, Condition>,
    /// They have no window of their own
    pub windowless: HashSet<u64>,
    /// How much later the sound of a strip comes
    pub delays_ms: HashMap<Strip, f64>,
    /// Times plugins weren't ready in time, since the start
    pub late: u64,
    /// Times the program with the plugins ended by itself
    pub crashes: u64,
}

pub(crate) enum Event {
    /// The layout or the plugins that were found changed
    Changed,
    Message(u64, FromHelper),
    Gone(u64),
    Open(u64),
    Retry(u64),
    Look(bool),
    /// Answered once all settings are known
    Save(Sender<()>),
    Stop,
}

/// The program with the plugins.
struct Helper {
    generation: u64,
    child: Child,
    input: ChildStdin,
    memory: Arc<Memory>,
    name: String,
    sound: Sound,
    ready: bool,
    /// Those it was told to load, with their delay once they are
    plugins: BTreeMap<u64, Option<Result<u32>>>,
    /// Those it hasn't answered about, in its order, and since when it's at the first
    loading: VecDeque<u64>,
    loading_since: Instant,
    titles: HashMap<u64, String>,
    lanes: HashMap<usize, HelperLane>,
}

struct HelperLane {
    signal: Arc<Signal>,
    chain: Vec<(u64, bool)>,
    /// Frames finished, and when that last changed
    progress: (u64, Instant),
}

/// What the engine was given for a strip
struct Inserted {
    generation: u64,
    engine: u64,
    stats: Arc<LaneStats>,
}

pub(crate) struct Manager {
    shared: Arc<Shared>,
    catalog: Catalog,
    events: Receiver<Event>,
    sender: Sender<Event>,
    helper: Option<Helper>,
    generation: u64,
    inserted: HashMap<usize, Inserted>,
    crashes: HashMap<u64, Vec<Instant>>,
    /// Those that are on their way back
    again: HashSet<u64>,
    /// It ended without anyone to blame, so many times in a row
    unexplained: u32,
    not_before: Option<Instant>,
    started: Instant,
    status: PluginStatus,
    late: u64,
    waiting: Vec<Sender<()>>,
}

fn name() -> String {
    let id = config::new_id();
    if cfg!(windows) { format!("Local\\busmix-{id}") } else { format!("/bm-{id}") }
}

impl Manager {
    pub fn new(shared: Arc<Shared>, catalog: Catalog, events: Receiver<Event>, sender: Sender<Event>) -> Self {
        Self {
            shared,
            catalog,
            events,
            sender,
            helper: None,
            generation: 0,
            inserted: HashMap::new(),
            crashes: HashMap::new(),
            again: HashSet::new(),
            unexplained: 0,
            not_before: None,
            started: Instant::now(),
            status: PluginStatus::default(),
            late: 0,
            waiting: vec![],
        }
    }

    pub fn run(mut self) {
        loop {
            // nothing to look after without plugins
            let event = if self.helper.is_some() || self.not_before.is_some() || !self.inserted.is_empty() {
                self.events.recv_timeout(CHECK)
            } else {
                self.events.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            let mut next = match event {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let mut stop = false;
            while let Some(event) = next {
                stop |= self.take(event);
                next = self.events.try_recv().ok();
            }
            if stop {
                break;
            }
            self.step();
        }
        let lanes: Vec<usize> = self.inserted.keys().copied().collect();
        lanes.into_iter().for_each(|l| self.take_out(l));
        self.end();
    }

    /// Whether to stop
    fn take(&mut self, event: Event) -> bool {
        match event {
            Event::Changed => {}
            Event::Stop => return true,
            Event::Look(again) => self.look(again),
            Event::Message(generation, message) => {
                if self.helper.as_ref().is_some_and(|h| h.generation == generation) {
                    self.hear(message);
                }
            }
            Event::Gone(generation) => {
                if self.helper.as_ref().is_some_and(|h| h.generation == generation) {
                    let culprit = self.helper.as_ref().map_or(0, |h| h.memory.culprit().load(SeqCst));
                    self.crashed(culprit);
                }
            }
            Event::Open(key) => {
                #[cfg(windows)]
                if let Some(helper) = &self.helper {
                    use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
                    // only the program in front can let another one come before it
                    let _ = unsafe { AllowSetForegroundWindow(helper.child.id()) };
                }
                self.tell(&ToHelper::Open { key });
            }
            Event::Retry(key) => {
                self.crashes.remove(&key);
                self.not_before = None;
                if let Some(helper) = &mut self.helper
                    && matches!(helper.plugins.get(&key), Some(Some(Err(_))))
                {
                    helper.plugins.remove(&key);
                }
            }
            Event::Save(done) => {
                if self.helper.as_ref().is_some_and(|h| h.ready) {
                    self.waiting.push(done);
                    self.tell(&ToHelper::Save);
                }
            }
        }
        false
    }

    fn look(&self, again: bool) {
        let sender = self.sender.clone();
        self.catalog.look(again, move || {
            let _ = sender.send(Event::Changed);
        });
    }

    fn hear(&mut self, message: FromHelper) {
        let Some(helper) = &mut self.helper else { return };
        if let FromHelper::Loaded { key, .. } | FromHelper::Failed { key, .. } = &message
            && helper.loading.contains(key)
        {
            helper.loading.retain(|k| k != key);
            helper.loading_since = Instant::now();
        }
        match message {
            FromHelper::Ready => helper.ready = true,
            FromHelper::Loaded { key, delay } => {
                if let Some(plugin) = helper.plugins.get_mut(&key) {
                    *plugin = Some(Ok(delay));
                    self.again.remove(&key);
                }
            }
            FromHelper::Failed { key, problem } => {
                if let Some(plugin) = helper.plugins.get_mut(&key) {
                    *plugin = Some(Err(problem));
                    self.again.remove(&key);
                }
            }
            FromHelper::State { key, state } => {
                if helper.plugins.contains_key(&key) {
                    lock(&self.shared.plugin_states).insert(key, state);
                }
            }
            FromHelper::NoWindow { key } => {
                self.status.windowless.insert(key);
            }
            FromHelper::Saved => self.waiting.clear(),
        }
    }

    /// If it can't be told, it's gone, and that's noticed elsewhere.
    fn tell(&mut self, message: &ToHelper) {
        if let Some(helper) = &mut self.helper {
            let _ = send(&mut helper.input, message);
        }
    }

    fn start(&mut self, sound: Sound) -> Result<()> {
        self.generation += 1;
        let (generation, name) = (self.generation, name());
        let memory = Arc::new(Memory::create(&name)?);
        let mut command = helper()?;
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn().map_err(|e| format!("plugins can't run: {e}"))?;
        let (input, output) = (child.stdin.take(), child.stdout.take());
        let (Some(mut input), Some(mut output)) = (input, output) else { return Err("plugins can't run".into()) };
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            while let Some(message) = receive(&mut output) {
                let _ = sender.send(Event::Message(generation, message));
            }
            let _ = sender.send(Event::Gone(generation));
        });
        let _ = send(&mut input, &ToHelper::Start { memory: name.clone(), rate: sound.rate, buffer: sound.buffer });
        self.helper = Some(Helper {
            generation,
            child,
            input,
            memory,
            name,
            sound,
            ready: false,
            plugins: BTreeMap::new(),
            loading: VecDeque::new(),
            loading_since: Instant::now(),
            titles: HashMap::new(),
            lanes: HashMap::new(),
        });
        self.started = Instant::now();
        Ok(())
    }

    /// Lets the program end, or ends it.
    fn end(&mut self) {
        let Some(Helper { mut child, input, .. }) = self.helper.take() else { return };
        self.waiting.clear();
        drop(input);
        let until = Instant::now() + Duration::from_millis(500);
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    /// The program ended or is ended, because of a plugin if that's known.
    fn crashed(&mut self, culprit: u64) {
        self.status.crashes += 1;
        let Some(helper) = &mut self.helper else { return };
        let _ = helper.child.kill();
        let _ = helper.child.wait();
        self.again.extend(helper.plugins.keys());
        self.helper = None;
        self.waiting.clear();
        let now = Instant::now();
        if culprit != 0 {
            let crashes = self.crashes.entry(culprit).or_default();
            crashes.retain(|t| now - *t < LATELY);
            crashes.push(now);
            return;
        }
        if now - self.started > LATELY {
            self.unexplained = 0;
        }
        self.unexplained += 1;
        // the first time at once, then after 1, 2, 4... seconds
        let wait = if self.unexplained == 1 { 0 } else { 1 << (self.unexplained - 2).min(6) };
        self.not_before = Some(now + Duration::from_secs(wait));
    }

    fn gave_up(&self, key: u64) -> bool {
        self.crashes.get(&key).is_some_and(|c| c.len() >= TRIES)
    }

    /// The plugin that doesn't start or doesn't finish its block.
    fn hanging(&mut self) -> Option<u64> {
        let helper = self.helper.as_mut()?;
        if let Some(first) = helper.loading.front().filter(|_| helper.loading_since.elapsed() > LOADS) {
            return Some(*first);
        }
        helper.lanes.iter_mut().find_map(|(lane, l)| {
            let (sent, done, current) = helper.memory.progress(*lane);
            if done != l.progress.0 || sent == done || current == 0 {
                l.progress = (done, Instant::now());
            }
            (l.progress.1.elapsed() > HANGS).then_some(current)
        })
    }

    fn step(&mut self) {
        let layout = lock(&self.shared.layout).clone();
        let strips = strips(&layout);
        let keys: HashSet<u64> = strips.iter().flat_map(|(_, _, plugins)| plugins.iter().map(|p| p.key)).collect();
        self.crashes.retain(|key, _| keys.contains(key));
        self.again.retain(|key| keys.contains(key));
        lock(&self.shared.plugin_states).retain(|key, _| keys.contains(key));

        if let Some(key) = self.hanging() {
            self.crashed(key);
        }
        if self.helper.as_ref().is_some_and(|h| h.sound != layout.sound) {
            // everything is loaded again, so it needs the settings of now
            let (done, saved) = channel();
            let mut later = vec![];
            self.take(Event::Save(done));
            let until = Instant::now() + Duration::from_secs(1);
            while !self.waiting.is_empty() && Instant::now() < until {
                match self.events.recv_timeout(CHECK) {
                    Ok(event @ (Event::Message(..) | Event::Gone(..))) => drop(self.take(event)),
                    Ok(other) => later.push(other),
                    Err(_) => {}
                }
            }
            drop(saved);
            self.end();
            later.into_iter().for_each(|event| drop(self.sender.send(event)));
        }

        // what can run
        let mut missing = false;
        let mut wanted = HashMap::new();
        for plugin in strips.iter().flat_map(|(_, _, plugins)| plugins.iter()) {
            match self.catalog.find(plugin.kind, &plugin.id) {
                Some(found) if !self.gave_up(plugin.key) => {
                    wanted.insert(plugin.key, found);
                }
                Some(_) => {}
                None => missing = true,
            }
        }
        let found = self.catalog.found();
        if missing && !found.complete {
            self.look(false);
        }

        let mut problem = None;
        if wanted.is_empty() {
            self.end();
        } else if self.helper.is_none() && self.not_before.is_none_or(|t| Instant::now() >= t) {
            self.not_before = None;
            if let Err(e) = self.start(layout.sound) {
                self.not_before = Some(Instant::now() + Duration::from_secs(5));
                problem = Some(e);
            }
        }
        if self.helper.as_ref().is_some_and(|h| h.ready) {
            self.load(&strips, &wanted);
            strips.iter().for_each(|(strip, _, plugins)| self.connect(strip.lane(), plugins, &wanted));
            // after the chains without them
            let helper = self.helper.as_mut();
            let gone: Vec<u64> =
                helper.map_or(vec![], |h| h.plugins.keys().filter(|k| !wanted.contains_key(k)).copied().collect());
            for key in gone {
                self.tell(&ToHelper::Unload { key });
                self.helper.iter_mut().for_each(|h| drop(h.plugins.remove(&key)));
            }
        }
        // without a plugin that could come back, the sound needn't wait
        for lane in self.inserted.keys().copied().collect::<Vec<_>>() {
            let plugins = strips.iter().find(|(s, _, _)| s.lane() == lane).map(|(_, _, p)| *p);
            if !plugins.is_some_and(|p| p.iter().any(|p| p.on && wanted.contains_key(&p.key))) {
                self.take_out(lane);
            }
        }
        self.report(&strips, &wanted, problem, found.complete);
    }

    fn load(&mut self, strips: &[(Strip, &str, &[PluginPlace])], wanted: &HashMap<u64, busmix_plugin_link::Plugin>) {
        for (_, strip, plugins) in strips {
            for plugin in *plugins {
                let (key, title) = (plugin.key, format!("{} - {strip}", plugin.name));
                let (Some(found), Some(helper)) = (wanted.get(&key), &mut self.helper) else { continue };
                let last = helper.titles.insert(key, title.clone());
                if let Entry::Vacant(place) = helper.plugins.entry(key) {
                    place.insert(None);
                    if helper.loading.is_empty() {
                        helper.loading_since = Instant::now();
                    }
                    helper.loading.push_back(key);
                    let state = lock(&self.shared.plugin_states).get(&key).cloned();
                    self.tell(&ToHelper::Load { key, plugin: found.clone(), title, state });
                } else if last.as_ref() != Some(&title) {
                    self.tell(&ToHelper::Title { key, title });
                }
            }
        }
    }

    /// Makes a strip's sound go through its plugins, once it's known which of them work.
    fn connect(&mut self, lane: usize, plugins: &[PluginPlace], wanted: &HashMap<u64, busmix_plugin_link::Plugin>) {
        let Some(helper) = &mut self.helper else { return };
        let state = |p: &PluginPlace| helper.plugins.get(&p.key).cloned().flatten();
        let here: Vec<&PluginPlace> = plugins.iter().filter(|p| wanted.contains_key(&p.key)).collect();
        let settled = here.iter().all(|p| state(p).is_some());
        let chain: Vec<(u64, bool)> =
            here.iter().filter(|p| matches!(state(p), Some(Ok(_)))).map(|p| (p.key, p.on)).collect();
        let active = chain.iter().any(|(_, on)| *on);
        if !settled && !helper.lanes.contains_key(&lane) {
            return;
        }
        let mut message = None;
        match helper.lanes.get_mut(&lane) {
            Some(l) if l.chain != chain => {
                l.chain = chain.clone();
                message = Some(ToHelper::Chain { lane, signal: None, plugins: chain });
            }
            Some(_) => {}
            None if active => {
                let name = format!("{}-{lane}", helper.name);
                let Ok(signal) = Signal::create(&name) else { return };
                let l = HelperLane { signal: Arc::new(signal), chain: chain.clone(), progress: (0, Instant::now()) };
                helper.lanes.insert(lane, l);
                message = Some(ToHelper::Chain { lane, signal: Some(name), plugins: chain });
            }
            None => {}
        }
        let engine = self.shared.engines.load(Acquire);
        let up_to_date = |i: &Inserted| i.generation == helper.generation && i.engine == engine;
        let insert = active && !self.inserted.get(&lane).is_some_and(up_to_date);
        let new = helper
            .lanes
            .get(&lane)
            .filter(|_| insert)
            .map(|l| Lane::new(helper.memory.clone(), lane, l.signal.clone(), helper.sound.rate));
        let generation = helper.generation;
        if let Some(message) = message {
            self.tell(&message);
        }
        if let Some(new) = new {
            let stats = new.stats();
            if self.patch(lane, Some(Box::new(new)), engine) {
                self.keep_count(lane);
                self.inserted.insert(lane, Inserted { generation, engine, stats });
            }
        }
        if !active {
            self.take_out(lane);
        }
    }

    /// False if the engine is another one by now or doesn't run. Then it's tried again.
    fn patch(&self, lane: usize, insert: Option<Box<dyn Insert>>, engine: u64) -> bool {
        let mut patch = lock(&self.shared.patch);
        if self.shared.engines.load(Acquire) != engine {
            return false;
        }
        let done = match lane.checked_sub(INPUTS) {
            None => patch.input_insert(lane, insert),
            Some(bus) => patch.bus_insert(bus, insert),
        };
        done.is_ok()
    }
    fn take_out(&mut self, lane: usize) {
        let engine = self.shared.engines.load(Acquire);
        let Some(inserted) = self.inserted.get(&lane) else { return };
        // a new engine starts without
        if inserted.engine != engine || self.patch(lane, None, engine) {
            self.keep_count(lane);
        }
    }
    fn keep_count(&mut self, lane: usize) {
        if let Some(old) = self.inserted.remove(&lane) {
            self.late += old.stats.late.load(Relaxed);
        }
    }

    fn report(
        &mut self,
        strips: &[(Strip, &str, &[PluginPlace])],
        wanted: &HashMap<u64, busmix_plugin_link::Plugin>,
        problem: Option<String>,
        complete: bool,
    ) {
        let rate = self.helper.as_ref().map_or(1, |h| h.sound.rate) as f64;
        let loaded = |key: u64| self.helper.as_ref().and_then(|h| h.plugins.get(&key)?.clone());
        self.status.plugins.clear();
        self.status.delays_ms.clear();
        for (strip, _, plugins) in strips {
            let mut delay = 0;
            for plugin in *plugins {
                let key = plugin.key;
                let condition = match loaded(key) {
                    _ if self.gave_up(key) => Condition::GaveUp,
                    _ if !wanted.contains_key(&key) && complete => Condition::Missing,
                    Some(Ok(frames)) => {
                        delay += if plugin.on { frames } else { 0 };
                        Condition::Works
                    }
                    Some(Err(problem)) => Condition::Failed(problem),
                    None => match &problem {
                        Some(problem) => Condition::Failed(problem.clone()),
                        None if self.again.contains(&key) => Condition::Again,
                        None => Condition::Starting,
                    },
                };
                self.status.plugins.insert(key, condition);
            }
            if let Some(inserted) = self.inserted.get(&strip.lane()) {
                let frames = inserted.stats.delay.load(Relaxed) + delay;
                self.status.delays_ms.insert(*strip, frames as f64 / rate * 1e3);
            }
        }
        let keys = &self.status.plugins;
        self.status.windowless.retain(|k| keys.contains_key(k));
        let running: u64 = self.inserted.values().map(|i| i.stats.late.load(Relaxed)).sum();
        self.status.late = self.late + running;
        *lock(&self.shared.plugin_status) = self.status.clone();
    }
}

/// All strips that have plugins, with their names.
fn strips(layout: &Layout) -> Vec<(Strip, &str, &[PluginPlace])> {
    let inputs = layout.inputs.iter().map(|i| (Strip::Input(i.index), &*i.name, &*i.plugins));
    let buses = layout.buses.iter().map(|b| (Strip::Bus(b.index), &*b.name, &*b.plugins));
    inputs.chain(buses).filter(|(_, _, plugins)| !plugins.is_empty()).collect()
}

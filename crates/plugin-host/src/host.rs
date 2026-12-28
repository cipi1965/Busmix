//! Does what the mixer says, in the main thread.

use crate::guard;
use crate::gui;
use crate::lane::{Lane, Stage};
use crate::plugin::{self, Instance};
use busmix_plugin_link::{FromHelper, Memory, Plugin, Result, ToHelper, receive, send, text};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// While a window is open, and while there's none
const REFRESH: Duration = Duration::from_millis(33);
const REST: Duration = Duration::from_millis(500);
/// How often settings are looked at while a window is open
const SETTINGS: Duration = Duration::from_secs(1);

struct Loaded {
    instance: Box<dyn Instance>,
    title: String,
    delay: u32,
    /// What the mixer has
    state: Option<Vec<u8>>,
}

struct Host {
    output: File,
    memory: Arc<Memory>,
    rate: u32,
    buffer: u32,
    plugins: BTreeMap<u64, Loaded>,
    lanes: HashMap<usize, (Lane, Vec<(u64, bool)>)>,
    looked: Instant,
}

thread_local!(static HOST: RefCell<Option<Host>> = const { RefCell::new(None) });

/// Runs `call` with the host. Everything here goes through the queue of the main thread, one after the other.
fn with(call: impl FnOnce(&mut Host)) {
    HOST.with_borrow_mut(|host| host.as_mut().map(call));
}

pub fn serve(output: File) {
    gui::prepare();
    let mut input = std::io::stdin().lock();
    let Some(ToHelper::Start { memory, rate, buffer }) = receive(&mut input) else { return };
    let memory = match Memory::open(&memory) {
        Ok(memory) => Arc::new(memory),
        Err(e) => return eprintln!("busmix-plugins: {e}"),
    };
    drop(input);
    guard::watch(memory.clone());
    let host =
        Host { output, memory, rate, buffer, plugins: BTreeMap::new(), lanes: HashMap::new(), looked: Instant::now() };
    HOST.set(Some(host));
    with(|host| host.tell(FromHelper::Ready));
    std::thread::spawn(|| {
        let mut input = std::io::stdin().lock();
        while let Some(message) = receive::<ToHelper>(&mut input) {
            gui::post(move || with(|host| host.does(message)));
        }
        // the mixer is gone
        guard::end(0);
    });
    let wait = Arc::new(std::sync::Mutex::new(REST));
    std::thread::spawn(move || {
        loop {
            let (done, finished) = std::sync::mpsc::channel();
            let next = wait.clone();
            gui::post(move || {
                with(|host| *next.lock().unwrap_or_else(|e| e.into_inner()) = host.look());
                let _ = done.send(());
            });
            let _ = finished.recv();
            let time = *wait.lock().unwrap_or_else(|e| e.into_inner());
            std::thread::sleep(time);
        }
    });
    gui::run();
}

/// The user closed a plugin's window.
pub fn closed(key: u64) {
    gui::post(move || {
        with(|host| {
            host.with_plugin(key, |p| p.instance.close());
            host.save(key);
        })
    });
}

impl Host {
    fn tell(&mut self, message: FromHelper) {
        if send(&mut self.output, &message).is_err() {
            guard::end(0);
        }
    }

    fn with_plugin<T>(&mut self, key: u64, call: impl FnOnce(&mut Loaded) -> T) -> Option<T> {
        let plugin = self.plugins.get_mut(&key)?;
        Some(guard::within(key, || call(plugin)))
    }

    fn does(&mut self, message: ToHelper) {
        match message {
            ToHelper::Start { .. } => {}
            ToHelper::Load { key, plugin, title, state } => {
                let message = match self.load(key, &plugin, title, state) {
                    Ok(delay) => FromHelper::Loaded { key, delay },
                    Err(problem) => FromHelper::Failed { key, problem },
                };
                self.tell(message);
            }
            ToHelper::Unload { key } => {
                let stopped = self.pause(key);
                if let Some(mut plugin) = self.plugins.remove(&key) {
                    guard::within(key, || {
                        plugin.instance.close();
                        // it can't end what still runs
                        if stopped { drop(plugin) } else { std::mem::forget(plugin) }
                    });
                }
            }
            ToHelper::Chain { lane, signal, plugins } => {
                if let Err(e) = self.chain(lane, signal, plugins) {
                    eprintln!("busmix-plugins: {e}");
                    guard::end(1);
                }
            }
            ToHelper::Open { key } => {
                guard::window(key);
                let opened = self.with_plugin(key, |p| p.instance.open(&p.title.clone()));
                if opened == Some(false) {
                    self.tell(FromHelper::NoWindow { key });
                }
            }
            ToHelper::Title { key, title } => {
                self.with_plugin(key, |p| {
                    p.instance.set_title(&title);
                    p.title = title;
                });
            }
            ToHelper::Save => {
                let keys: Vec<u64> = self.plugins.keys().copied().collect();
                keys.into_iter().for_each(|k| self.save(k));
                self.tell(FromHelper::Saved);
            }
        }
    }

    fn load(&mut self, key: u64, plugin: &Plugin, title: String, state: Option<String>) -> Result<u32> {
        let state = state.and_then(|s| text::decode(&s));
        let rate = self.rate;
        let instance = guard::within(key, || plugin::load(key, plugin, rate, state.as_deref()))?;
        let delay = guard::within(key, || instance.delay());
        self.plugins.insert(key, Loaded { instance, title, delay, state });
        Ok(delay)
    }

    fn stages(&self, plugins: &[(u64, bool)], without: Option<u64>) -> Vec<Stage> {
        let on = plugins.iter().filter(|(key, on)| *on && Some(*key) != without);
        on.filter_map(|(key, _)| Some(Stage { key: *key, processor: self.plugins.get(key)?.instance.processor() }))
            .collect()
    }

    fn chain(&mut self, index: usize, signal: Option<String>, plugins: Vec<(u64, bool)>) -> Result<()> {
        if let Some(signal) = signal {
            let lane = Lane::start(self.memory.clone(), index, &signal, self.rate, self.buffer)?;
            self.lanes.insert(index, (lane, vec![]));
        }
        let stages = self.stages(&plugins, None);
        let (lane, now) = self.lanes.get_mut(&index).ok_or("there's no such lane")?;
        *now = plugins;
        lane.set(stages);
        Ok(())
    }

    /// Stops a plugin's processor, until its lane is set again. False if it doesn't stop.
    fn pause(&mut self, key: u64) -> bool {
        let Some(index) = self.lanes.iter().find(|(_, (_, p))| p.iter().any(|(k, _)| *k == key)).map(|(i, _)| *i)
        else {
            return true;
        };
        let stages = self.stages(&self.lanes[&index].1, Some(key));
        self.lanes.get_mut(&index).is_none_or(|(lane, _)| lane.set(stages))
    }
    fn go_on(&mut self, key: u64) {
        let lane = self.lanes.iter().find(|(_, (_, p))| p.iter().any(|(k, _)| *k == key));
        if let Some((index, plugins)) = lane.map(|(i, (_, p))| (*i, p.clone())) {
            let _ = self.chain(index, None, plugins);
        }
    }

    /// Tells the mixer a plugin's settings, if they have changed.
    fn save(&mut self, key: u64) {
        let changed = self.with_plugin(key, |p| {
            let state = p.instance.state().filter(|s| Some(s) != p.state.as_ref())?;
            let message = FromHelper::State { key, state: text::encode(&state) };
            p.state = Some(state);
            Some(message)
        });
        if let Some(message) = changed.flatten() {
            self.tell(message);
        }
    }

    /// Notices what plugins don't say. Returns when to look again.
    fn look(&mut self) -> Duration {
        let look_at_settings = self.looked.elapsed() >= SETTINGS;
        if look_at_settings {
            self.looked = Instant::now();
        }
        let keys: Vec<u64> = self.plugins.keys().copied().collect();
        let mut open = false;
        for key in keys {
            let windowed = self.with_plugin(key, |p| {
                let open = p.instance.has_window();
                if open {
                    p.instance.refresh();
                }
                open
            });
            if windowed == Some(true) {
                open = true;
                if look_at_settings {
                    self.save(key);
                }
            }
            if self.with_plugin(key, |p| p.instance.wants_restart()) == Some(true) && self.pause(key) {
                match self.with_plugin(key, |p| p.instance.restart()) {
                    Some(Err(problem)) => self.tell(FromHelper::Failed { key, problem }),
                    _ => self.go_on(key),
                }
            }
            let delay = self.with_plugin(key, |p| {
                let delay = p.instance.delay();
                (std::mem::replace(&mut p.delay, delay) != delay).then_some(delay)
            });
            if let Some(delay) = delay.flatten() {
                self.tell(FromHelper::Loaded { key, delay });
            }
        }
        if open { REFRESH } else { REST }
    }
}

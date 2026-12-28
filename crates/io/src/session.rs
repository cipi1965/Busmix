//! Runs a mixer: opens what the configuration names, and reopens whatever fails or comes back.

use crate::catalog::{Catalog, Found};
use crate::config::{self, Bus, Config, From, Input, Sound, Source, check_name, new_id};
use crate::files::{self, Only};
use crate::plugins::{Event, Manager, PluginPlace, PluginStatus, Strip};
use crate::stream::{InputFn, Stream};
use crate::{Cable, Compressor, Device, Equalizer, Gate, Result, clock, platform};
use busmix_engine::{BUSES, Controls, Engine, INPUTS, LinkStats, Master, Patch, Routes, SOURCES, engine, link};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CHECK: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_secs(1);

/// An input. `index` is its place in [`Controls`], which stays the same until it's removed.
#[derive(Clone, Debug, PartialEq)]
pub struct InputPlace {
    pub index: usize,
    pub id: String,
    /// For controllers, among the inputs
    pub number: u32,
    pub name: String,
    pub sources: Vec<SourcePlace>,
    /// In the order the sound goes through them
    pub plugins: Vec<PluginPlace>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourcePlace {
    pub index: usize,
    pub from: From,
    /// An application is also heard directly
    pub direct: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Goes {
    /// To a device, by its ID or name, or `default`
    Device(String),
    /// To other buses, and to applications if it's a microphone
    Virtual { microphone: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct BusPlace {
    pub index: usize,
    pub id: String,
    /// For controllers, among those of its kind
    pub number: u32,
    pub name: String,
    pub goes: Goes,
    pub plugins: Vec<PluginPlace>,
}

/// What there is, in the order it's shown. Levels and routes are in [`Controls`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub sound: Sound,
    pub inputs: Vec<InputPlace>,
    pub buses: Vec<BusPlace>,
    /// Goes up with each change
    pub version: u64,
}

impl Goes {
    pub fn is_physical(&self) -> bool {
        matches!(self, Goes::Device(_))
    }
}

/// The wanted number if it's free
fn number(wanted: u32, used: impl Iterator<Item = u32> + Clone) -> u32 {
    if wanted > 0 && used.clone().all(|u| u != wanted) { wanted } else { config::free_number(used) }
}

impl Layout {
    fn input_numbers(&self) -> impl Iterator<Item = u32> + Clone {
        self.inputs.iter().map(|i| i.number)
    }
    fn bus_numbers(&self, physical: bool) -> impl Iterator<Item = u32> + Clone {
        self.buses.iter().filter(move |b| b.goes.is_physical() == physical).map(|b| b.number)
    }
    pub fn input(&self, index: usize) -> Option<&InputPlace> {
        self.inputs.iter().find(|i| i.index == index)
    }
    pub fn bus(&self, index: usize) -> Option<&BusPlace> {
        self.buses.iter().find(|b| b.index == index)
    }

    pub fn plugins(&self, strip: Strip) -> &[PluginPlace] {
        match strip {
            Strip::Input(index) => self.input(index).map_or(&[], |i| &i.plugins),
            Strip::Bus(index) => self.bus(index).map_or(&[], |b| &b.plugins),
        }
    }
    fn plugins_mut(&mut self, strip: Strip) -> Option<&mut Vec<PluginPlace>> {
        match strip {
            Strip::Input(index) => self.inputs.iter_mut().find(|i| i.index == index).map(|i| &mut i.plugins),
            Strip::Bus(index) => self.buses.iter_mut().find(|b| b.index == index).map(|b| &mut b.plugins),
        }
    }
    fn all_plugins(&mut self) -> impl Iterator<Item = &mut Vec<PluginPlace>> {
        self.inputs.iter_mut().map(|i| &mut i.plugins).chain(self.buses.iter_mut().map(|b| &mut b.plugins))
    }

    /// A name nothing else has: this one, or with a number after it.
    pub fn free_name(&self, name: &str) -> String {
        let taken =
            |n: &str| self.inputs.iter().map(|i| &i.name).chain(self.buses.iter().map(|b| &b.name)).any(|x| x == n);
        let numbered = (2..).map(|n| format!("{name} {n}"));
        std::iter::once(name.to_owned()).chain(numbered).find(|n| !taken(n)).unwrap_or_default()
    }

    fn cables(&self) -> Vec<Cable> {
        let outputs = self.inputs.iter().filter(|i| i.sources.iter().any(|s| s.from == From::Output));
        let outputs = outputs.map(|i| Cable { id: i.id.clone(), name: i.name.clone(), microphone: false });
        let microphones = self.buses.iter().filter(|b| b.goes == Goes::Virtual { microphone: true });
        let microphones = microphones.map(|b| Cable { id: b.id.clone(), name: b.name.clone(), microphone: true });
        microphones.chain(outputs).collect()
    }

    /// What has to be connected to which slot, most important first.
    fn wants(&self) -> Vec<(usize, Want)> {
        let buses = self.buses.iter().filter_map(|b| {
            let want = match &b.goes {
                Goes::Device(device) => Want::Output(device.clone()),
                Goes::Virtual { microphone: true } => Want::Microphone(b.id.clone()),
                Goes::Virtual { microphone: false } => return None,
            };
            Some((SOURCES + b.index, want))
        });
        let sources = self.inputs.iter().flat_map(|i| {
            i.sources.iter().map(move |s| {
                let from = match &s.from {
                    From::Output => Origin::Apps(i.id.clone()),
                    from => Origin::Other(from.clone(), s.direct),
                };
                (s.index, Want::Source(i.index, from))
            })
        });
        buses.chain(sources).collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Origin {
    /// What applications play to the virtual output with this ID
    Apps(String),
    /// With whether an application is also heard directly
    Other(From, bool),
}

/// Something to be connected.
#[derive(Clone, Debug, PartialEq)]
enum Want {
    /// Into this input
    Source(usize, Origin),
    Output(String),
    /// With its ID
    Microphone(String),
}

/// What a source or bus is connected to and how it's doing.
#[derive(Clone, Debug, Default)]
pub struct SlotStatus {
    /// There is nothing to connect it to
    pub unused: bool,
    /// The device's or application's name
    pub name: String,
    /// Why it isn't running
    pub problem: Option<String>,
    pub rate: u32,
    /// Frames in each block, and the fewest and most the device can have. 0 if it isn't the device's to say.
    pub block: u32,
    pub blocks: [u32; 2],
    pub frames: u64,
    /// Only digital silence came in so far
    pub silent: bool,
    /// Times audio was missing: reported by the system, or because this side ran dry or too far ahead
    pub glitches: u64,
    pub drift_ppm: f64,
    /// Of the mixer's own buffering
    pub delay_ms: f64,
    /// Times it was opened
    pub opened: u64,
}

/// By place, like [`Controls`].
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub sources: Vec<SlotStatus>,
    pub buses: Vec<SlotStatus>,
    /// The bus whose device is the clock. Without one, the computer's own clock is used.
    pub master: Option<usize>,
    /// Why the virtual devices aren't as they should be
    pub cables: Option<String>,
}

pub(crate) struct Shared {
    pub layout: Mutex<Layout>,
    changed: Condvar,
    status: Mutex<Status>,
    stop: AtomicBool,
    engine: Mutex<Engine>,
    pub patch: Mutex<Patch>,
    /// Goes up when there's another engine, which has none of what the last one was given
    pub engines: AtomicU64,
    /// By key, as text
    pub plugin_states: Mutex<HashMap<u64, String>>,
    pub plugin_status: Mutex<PluginStatus>,
    /// Which stream runs the engine: 0 is the timer
    clock: AtomicU64,
    controls: Arc<Controls>,
}

pub struct Session {
    shared: Arc<Shared>,
    events: Sender<Event>,
    catalog: Catalog,
    next_key: AtomicU64,
    threads: Vec<JoinHandle<()>>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn free(used: impl Iterator<Item = usize> + Clone, most: usize, what: &str) -> Result<usize> {
    (0..most).find(|i| !used.clone().any(|u| u == *i)).ok_or(format!("there can be {most} {what}"))
}

fn set_levels(routes: &Routes, levels: &BTreeMap<String, f32>, layout: &Layout) {
    let buses = layout.buses.iter().filter_map(|b| Some((b.index, levels.get(&b.id)?)));
    buses.for_each(|(bus, db)| routes.set_db(bus, *db));
}

impl Session {
    /// Without `only`, the virtual devices stay as they are, and only those that are there already work.
    pub fn start(config: &Config, only: Option<Only>) -> Result<Self> {
        config.check()?;
        let controls = Arc::new(Controls::default());
        let (engine, patch) = engine(config.sound.rate, controls.clone());
        let shared = Arc::new(Shared {
            layout: Mutex::new(Layout { sound: config.sound, ..Default::default() }),
            changed: Condvar::new(),
            status: Mutex::new(Status {
                sources: vec![SlotStatus::default(); SOURCES],
                buses: vec![SlotStatus::default(); BUSES],
                master: None,
                cables: None,
            }),
            stop: AtomicBool::new(false),
            engine: Mutex::new(engine),
            patch: Mutex::new(patch),
            engines: AtomicU64::new(0),
            plugin_states: Mutex::default(),
            plugin_status: Mutex::default(),
            clock: AtomicU64::new(0),
            controls,
        });
        let (events, heard) = channel();
        let catalog = Catalog::load();
        let manager = Manager::new(shared.clone(), catalog.clone(), heard, events.clone());
        let threads = vec![];
        let mut session = Self { shared: shared.clone(), events, catalog, next_key: AtomicU64::new(1), threads };
        let config = &config.clone().numbered();
        // first all buses, so that everything can be sent to them
        let buses = config.buses.iter().map(|b| session.add_bus(&Bus { to: vec![], ..b.clone() }));
        let buses = buses.collect::<Result<Vec<_>>>()?;
        for (bus, from) in config.buses.iter().zip(buses) {
            session.send(from, bus);
        }
        config.inputs.iter().try_for_each(|i| session.add_input(i).map(drop))?;
        let (run, sound) = (shared, config.sound);
        let supervisor = std::thread::Builder::new().name("supervisor".into());
        let supervisor = supervisor.spawn(move || Supervisor::new(run, sound, only).run());
        session.threads.push(supervisor.map_err(|e| e.to_string())?);
        let plugins = std::thread::Builder::new().name("plugins".into()).spawn(move || manager.run());
        session.threads.push(plugins.map_err(|e| e.to_string())?);
        session.tell(Event::Changed);
        Ok(session)
    }

    /// Faders, buttons, routes and meters.
    pub fn controls(&self) -> &Arc<Controls> {
        &self.shared.controls
    }
    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }
    pub fn layout(&self) -> Layout {
        lock(&self.shared.layout).clone()
    }

    fn edit<T>(&self, change: impl FnOnce(&mut Layout) -> T) -> T {
        let mut layout = lock(&self.shared.layout);
        let result = change(&mut layout);
        layout.version += 1;
        self.shared.changed.notify_all();
        drop(layout);
        self.tell(Event::Changed);
        result
    }
    fn tell(&self, event: Event) {
        // it's gone only when the session is
        let _ = self.events.send(event);
    }

    /// Changes the sample rate or the buffer. The sound stops for a moment.
    pub fn set_sound(&self, sound: Sound) -> Result<()> {
        sound.check()?;
        if sound != self.layout().sound {
            self.edit(|l| l.sound = sound);
        }
        Ok(())
    }

    /// Adds an input with its sources at the end. Buses that aren't there are left out.
    pub fn add_input(&self, input: &Input) -> Result<usize> {
        check_name(&input.name)?;
        let layout = self.layout();
        let index = free(layout.inputs.iter().map(|i| i.index), INPUTS, "inputs")?;
        let strip = &self.controls().inputs[index];
        strip.reset();
        strip.level.set_db(input.gain);
        strip.level.mute.store(input.mute, Relaxed);
        strip.solo.store(input.solo, Relaxed);
        input.gate.apply(&strip.effects.gate);
        input.equalizer.apply(&strip.effects.equalizer);
        input.compressor.apply(&strip.effects.compressor);
        set_levels(&strip.routes, &input.levels, &layout);
        layout.buses.iter().filter(|b| input.to.contains(&b.id)).for_each(|b| strip.route(b.index, true));
        let plugins = self.places(&input.plugins);
        let (id, name) = (input.id.clone(), input.name.clone());
        self.edit(|l| {
            let number = number(input.number, l.input_numbers());
            l.inputs.push(InputPlace { index, id, number, name, sources: vec![], plugins });
        });
        let added = input.sources.iter().try_for_each(|s| self.add_source(index, s).map(drop));
        added.inspect_err(|_| self.remove_input(index))?;
        Ok(index)
    }
    pub fn rename_input(&self, index: usize, name: &str) -> Result<()> {
        check_name(name)?;
        self.edit(|l| l.inputs.iter_mut().filter(|i| i.index == index).for_each(|i| i.name = name.trim().into()));
        Ok(())
    }
    pub fn remove_input(&self, index: usize) {
        self.edit(|l| l.inputs.retain(|i| i.index != index));
        // unused, it must not keep others silent
        self.controls().inputs[index].reset();
    }

    pub fn add_source(&self, input: usize, source: &Source) -> Result<usize> {
        let level = |index: usize| {
            let level = &self.controls().sources[index];
            level.reset();
            level.set_db(source.gain);
            level.mute.store(source.mute, Relaxed);
        };
        self.edit(|l| {
            let used = l.inputs.iter().flat_map(|i| i.sources.iter().map(|s| s.index));
            let index = free(used, SOURCES, "sources")?;
            let input = l.inputs.iter_mut().find(|i| i.index == input).ok_or("the input is gone")?;
            if source.from == From::Output && input.sources.iter().any(|s| s.from == From::Output) {
                return Err(format!("{} is a virtual output already", input.name));
            }
            level(index);
            input.sources.push(SourcePlace { index, from: source.from.clone(), direct: source.direct });
            Ok(index)
        })
    }
    /// Whether an application is also heard directly.
    pub fn set_direct(&self, source: usize, direct: bool) {
        self.edit(|l| {
            let all = l.inputs.iter_mut().flat_map(|i| &mut i.sources);
            all.filter(|s| s.index == source).for_each(|s| s.direct = direct);
        });
    }
    pub fn remove_source(&self, source: usize) {
        self.edit(|l| l.inputs.iter_mut().for_each(|i| i.sources.retain(|s| s.index != source)));
    }

    /// Adds a bus at the end of its kind. Buses it would go to that aren't there are left out.
    pub fn add_bus(&self, bus: &Bus) -> Result<usize> {
        check_name(&bus.name)?;
        let index = free(self.layout().buses.iter().map(|b| b.index), BUSES, "buses")?;
        self.controls().open_bus(index);
        let level = &self.controls().buses[index].level;
        level.set_db(bus.gain);
        level.mute.store(bus.mute, Relaxed);
        let goes = match &bus.device {
            Some(device) => Goes::Device(device.clone()),
            None => Goes::Virtual { microphone: bus.microphone },
        };
        let (id, name, plugins) = (bus.id.clone(), bus.name.clone(), self.places(&bus.plugins));
        self.edit(|l| {
            let number = number(bus.number, l.bus_numbers(goes.is_physical()));
            l.buses.push(BusPlace { index, id, number, name, goes, plugins });
        });
        self.send(index, bus);
        Ok(index)
    }
    fn send(&self, from: usize, bus: &Bus) {
        let layout = self.layout();
        set_levels(&self.controls().buses[from].routes, &bus.levels, &layout);
        let to = layout.buses.iter().filter(|b| bus.to.contains(&b.id));
        // checked before, or a copy of a bus that makes no loop
        to.for_each(|b| {
            self.controls().send_bus(from, b.index, true);
        });
    }
    /// The new name also shows in the system's lists, if it's a microphone.
    pub fn rename_bus(&self, index: usize, name: &str) -> Result<()> {
        check_name(name)?;
        self.edit(|l| l.buses.iter_mut().filter(|b| b.index == index).for_each(|b| b.name = name.trim().into()));
        Ok(())
    }
    pub fn set_goes(&self, index: usize, goes: Goes) {
        self.edit(|l| {
            // of the other kind, it needs one of those
            let other = number(0, l.bus_numbers(goes.is_physical()));
            for bus in l.buses.iter_mut().filter(|b| b.index == index) {
                if bus.goes.is_physical() != goes.is_physical() {
                    bus.number = other;
                }
                bus.goes = goes.clone();
            }
        });
    }
    pub fn remove_bus(&self, index: usize) {
        self.edit(|l| l.buses.retain(|b| b.index != index));
        self.controls().close_bus(index);
    }

    fn places(&self, plugins: &[config::Plugin]) -> Vec<PluginPlace> {
        let mut states = lock(&self.shared.plugin_states);
        let place = |p: &config::Plugin| {
            let key = self.next_key.fetch_add(1, Relaxed);
            if !p.state.is_empty() {
                states.insert(key, p.state.clone());
            }
            PluginPlace::new(key, p)
        };
        plugins.iter().map(place).collect()
    }
    /// Adds a plugin at the end of a strip's. Returns its key.
    pub fn add_plugin(&self, strip: Strip, plugin: &config::Plugin) -> Result<u64> {
        plugin.check()?;
        let place = self.places(std::slice::from_ref(plugin)).remove(0);
        let key = place.key;
        self.edit(|l| {
            let plugins = l.plugins_mut(strip).ok_or("the strip is gone")?;
            if plugins.len() >= config::PLUGINS {
                return Err(format!("there can be {} plugins on a strip", config::PLUGINS));
            }
            plugins.push(place);
            Ok(key)
        })
    }
    pub fn remove_plugin(&self, key: u64) {
        self.edit(|l| l.all_plugins().for_each(|all| all.retain(|p| p.key != key)));
    }
    pub fn set_plugin_on(&self, key: u64, on: bool) {
        self.edit(|l| l.all_plugins().flatten().filter(|p| p.key == key).for_each(|p| p.on = on));
    }
    /// Moves a plugin to another place among those of its strip.
    pub fn move_plugin(&self, key: u64, to: usize) {
        self.edit(|l| {
            for all in l.all_plugins() {
                if let Some(at) = all.iter().position(|p| p.key == key) {
                    let plugin = all.remove(at);
                    all.insert(to.min(all.len()), plugin);
                }
            }
        });
    }
    /// Shows a plugin's own window.
    pub fn open_plugin(&self, key: u64) {
        self.tell(Event::Open(key));
    }
    /// Starts one again that stopped working too often, or didn't start.
    pub fn retry_plugin(&self, key: u64) {
        self.tell(Event::Retry(key));
    }
    pub fn plugin_status(&self) -> PluginStatus {
        lock(&self.shared.plugin_status).clone()
    }
    /// The plugins on this computer, as far as known. [`Session::look_for_plugins`] finds out more.
    pub fn found_plugins(&self) -> Found {
        self.catalog.found()
    }
    /// With `again`, those that didn't work are tried again too.
    pub fn look_for_plugins(&self, again: bool) {
        self.tell(Event::Look(again));
    }
    /// Asks plugins for settings that have just changed, so that [`Session::config`] has them.
    pub fn update_plugins(&self) {
        let (done, saved) = channel();
        self.tell(Event::Save(done));
        // it's dropped when they're all here
        let _ = saved.recv_timeout(Duration::from_secs(1));
    }

    /// Adds a copy of a bus with its level and sends, and everything that's sent to it.
    pub fn duplicate_bus(&self, index: usize) -> Result<usize> {
        let layout = self.layout();
        let at = layout.buses.iter().position(|b| b.index == index).ok_or("the bus is gone")?;
        let mut bus = self.config().buses.swap_remove(at);
        bus.id = new_id();
        bus.name = layout.free_name(&bus.name);
        let copy = self.add_bus(&bus)?;
        let controls = self.controls();
        let inputs = layout.inputs.iter().map(|i| &controls.inputs[i.index].routes);
        let routes = inputs.chain(layout.buses.iter().map(|b| &controls.buses[b.index].routes));
        routes.for_each(|r| r.set_db(copy, r.db(index)));
        layout.inputs.iter().filter(|i| controls.inputs[i.index].routed(index)).for_each(|i| {
            controls.inputs[i.index].route(copy, true);
        });
        layout.buses.iter().filter(|b| controls.buses[b.index].routed(index)).for_each(|b| {
            controls.send_bus(b.index, copy, true);
        });
        Ok(copy)
    }
    /// Adds a copy of an input. It isn't a virtual output, as the one it's a copy of keeps that.
    pub fn duplicate_input(&self, index: usize) -> Result<usize> {
        let layout = self.layout();
        let at = layout.inputs.iter().position(|i| i.index == index).ok_or("the input is gone")?;
        let mut input = self.config().inputs.swap_remove(at);
        input.id = new_id();
        input.name = layout.free_name(&input.name);
        input.sources.retain(|s| s.from != From::Output);
        self.add_input(&input)
    }

    /// The setup as it is now, for saving.
    pub fn config(&self) -> Config {
        let (controls, layout) = (self.controls(), self.layout());
        // what a fader shows; exact values would never look tidy
        let round = |db: f32| (db * 10.0).round() / 10.0;
        let to = |routed: &dyn Fn(usize) -> bool| {
            layout.buses.iter().filter(|b| routed(b.index)).map(|b| b.id.clone()).collect()
        };
        let levels = |routes: &Routes| {
            let levels = layout.buses.iter().map(|b| (b.id.clone(), round(routes.db(b.index))));
            levels.filter(|(_, db)| *db != 0.0).collect()
        };
        let states = lock(&self.shared.plugin_states);
        let plugin = |p: &PluginPlace| config::Plugin {
            kind: p.kind,
            id: p.id.clone(),
            name: p.name.clone(),
            maker: p.maker.clone(),
            on: p.on,
            state: states.get(&p.key).cloned().unwrap_or_default(),
        };
        let source = |s: &SourcePlace| {
            let level = &controls.sources[s.index];
            let (gain, mute) = (round(level.db()), level.mute.load(Relaxed));
            Source { from: s.from.clone(), direct: s.direct, gain, mute }
        };
        let input = |i: &InputPlace| {
            let strip = &controls.inputs[i.index];
            Input {
                id: i.id.clone(),
                number: i.number,
                name: i.name.clone(),
                gain: round(strip.level.db()),
                mute: strip.level.mute.load(Relaxed),
                solo: strip.solo.load(Relaxed),
                to: to(&|b| strip.routed(b)),
                levels: levels(&strip.routes),
                gate: Gate::of(&strip.effects.gate),
                equalizer: Equalizer::of(&strip.effects.equalizer),
                compressor: Compressor::of(&strip.effects.compressor),
                plugins: i.plugins.iter().map(plugin).collect(),
                sources: i.sources.iter().map(source).collect(),
            }
        };
        let bus = |b: &BusPlace| {
            let bus = &controls.buses[b.index];
            let (device, microphone) = match &b.goes {
                Goes::Device(device) => (Some(device.clone()), false),
                Goes::Virtual { microphone } => (None, *microphone),
            };
            Bus {
                id: b.id.clone(),
                number: b.number,
                name: b.name.clone(),
                device,
                microphone,
                gain: round(bus.level.db()),
                mute: bus.level.mute.load(Relaxed),
                to: to(&|t| bus.routed(t)),
                levels: levels(&bus.routes),
                plugins: b.plugins.iter().map(plugin).collect(),
            }
        };
        Config {
            sound: layout.sound,
            inputs: layout.inputs.iter().map(input).collect(),
            buses: layout.buses.iter().map(bus).collect(),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stop.store(true, SeqCst);
        self.tell(Event::Stop);
        self.shared.changed.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Keeps the mixer going while no output is connected, so that virtual microphones still work.
struct Timer(Arc<AtomicBool>, Option<JoinHandle<()>>);

impl Timer {
    fn start(shared: Arc<Shared>, rate: u32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let run = move || {
            let frames = rate as usize / 100;
            let mut out = vec![[0.0; 2]; frames];
            clock::every_block(frames, rate, &stopped, |now| {
                if shared.clock.load(Acquire) == 0
                    && let Ok(mut engine) = shared.engine.try_lock()
                {
                    engine.render(None, &mut out, now);
                }
            });
        };
        // without it only the case it's for doesn't work
        Self(stop, std::thread::Builder::new().name("timer".into()).spawn(run).ok())
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        self.0.store(true, SeqCst);
        if let Some(thread) = self.1.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
struct Slot {
    want: Option<Want>,
    stream: Option<Stream>,
    /// The device it's connected to, to notice when `default` means another one
    device: Option<String>,
    name: String,
    link: Option<LinkStats>,
    problem: Option<String>,
    retry: Option<Instant>,
    opened: u64,
    /// Glitches of earlier streams
    glitches: u64,
}

impl Slot {
    fn glitches_now(&self) -> u64 {
        let lost = self.stream.as_ref().map_or(0, |s| s.activity.lost.load(Relaxed));
        lost + self.link.as_ref().map_or(0, |l| l.underruns() + l.resyncs())
    }
}

struct Supervisor {
    shared: Arc<Shared>,
    timer: Option<Timer>,
    /// What everything open was opened with
    sound: Sound,
    /// Sources, then buses
    slots: Vec<Slot>,
    master: Option<usize>,
    only: Option<Only>,
    /// The layout's version that `slots` follow
    version: u64,
    /// When to set the virtual devices again, unless that worked
    cables: Option<Instant>,
    cable_problem: Option<String>,
    generation: u64,
    /// The default input and output last seen that weren't our own
    defaults: [Option<String>; 2],
}

fn resolve<'a>(devices: &'a [Device], wanted: &str, input: bool) -> Result<&'a Device> {
    let usable = |d: &&Device| if input { d.inputs > 0 } else { d.outputs > 0 };
    let found = if wanted == "default" {
        devices.iter().filter(usable).find(|d| if input { d.default_input } else { d.default_output })
    } else {
        let mut all = devices.iter().filter(usable);
        all.clone().find(|d| d.id == wanted).or_else(|| all.find(|d| d.name == wanted))
    };
    let device = found.ok_or("not connected")?;
    if device.own {
        return Err("that's one of the mixer's own virtual devices: choose a real one".into());
    }
    Ok(device)
}

/// Windows makes an output that has just appeared the default, and so may the user, to send everything to the mixer.
/// The mixer itself must still use a real one: the last default before that or, if that's gone, a built-in one.
fn real_defaults(devices: &mut [Device], last: &mut [Option<String>; 2]) {
    fn flag(d: &mut Device, output: bool) -> &mut bool {
        if output { &mut d.default_output } else { &mut d.default_input }
    }
    for output in [false, true] {
        let last = &mut last[output as usize];
        let Some(current) = devices.iter_mut().position(|d| *flag(d, output)) else { continue };
        if !devices[current].own {
            *last = Some(devices[current].id.clone());
            continue;
        }
        let built_in = |d: &Device| d.built_in && !d.own && if output { d.outputs > 0 } else { d.inputs > 0 };
        let real = devices.iter().position(|d| Some(&d.id) == last.as_ref());
        if let Some(real) = real.or_else(|| devices.iter().position(built_in)) {
            *flag(&mut devices[current], output) = false;
            *flag(&mut devices[real], output) = true;
        }
    }
}

const DEFAULTS: &str = "last-devices";

/// The last real defaults of an earlier run: ours may already be the default when this one starts. Without them it
/// works too, only less well, so problems with the file aren't reported.
fn load_defaults() -> [Option<String>; 2] {
    let text = files::folder().ok().and_then(|f| std::fs::read_to_string(f.join(DEFAULTS)).ok()).unwrap_or_default();
    let mut lines = text.lines().map(|l| Some(l.to_owned()).filter(|l| !l.is_empty()));
    [(); 2].map(|()| lines.next().flatten())
}
fn save_defaults(last: &[Option<String>; 2]) {
    let [input, output] = last.each_ref().map(|d| d.as_deref().unwrap_or_default());
    let _ = files::folder().and_then(|f| files::write(&f.join(DEFAULTS), &format!("{input}\n{output}\n")));
}

/// What to call something before it's connected.
fn label(want: &Want, devices: &[Device]) -> String {
    let device = |d: &str, input| resolve(devices, d, input).map_or_else(|_| d.to_owned(), |d| d.name.clone());
    match want {
        Want::Source(_, Origin::Other(from, _)) => match from {
            From::Device(d) if d == "default" => "Default input".into(),
            From::Device(d) => device(d, true),
            From::App(app) => platform::app_name(app),
            From::Tone(hz) => format!("{hz} Hz tone"),
            From::Output => String::new(),
        },
        Want::Source(_, Origin::Apps(_)) => "Output in apps".into(),
        Want::Output(d) if d == "default" => "Default output".into(),
        Want::Output(d) => device(d, false),
        Want::Microphone(_) => "Microphone in apps".into(),
    }
}

impl Supervisor {
    fn new(shared: Arc<Shared>, sound: Sound, only: Option<Only>) -> Self {
        Self {
            timer: Some(Timer::start(shared.clone(), sound.rate)),
            shared,
            sound,
            slots: (0..SOURCES + BUSES).map(|_| Slot::default()).collect(),
            master: None,
            only,
            version: u64::MAX,
            cables: None,
            cable_problem: None,
            generation: 0,
            defaults: load_defaults(),
        }
    }

    fn run(mut self) {
        while !self.shared.stop.load(SeqCst) {
            self.step();
            let layout = lock(&self.shared.layout);
            let same = |l: &mut Layout| l.version == self.version && !self.shared.stop.load(SeqCst);
            drop(self.shared.changed.wait_timeout_while(layout, CHECK, same));
        }
        (0..self.slots.len()).for_each(|i| self.close(i));
    }

    /// Creates, renames and removes our virtual devices.
    fn set_cables(&mut self, layout: &Layout) {
        if self.only.is_none() {
            return;
        }
        let result = platform::set_cables(&layout.cables(), self.sound.rate);
        self.cables = (result != Ok(true)).then(|| Instant::now() + CHECK);
        self.cable_problem = result.err();
    }

    /// Ends everything that runs with the old settings. What follows opens it again.
    fn set_sound(&mut self, sound: Sound) {
        for i in 0..self.slots.len() {
            self.close(i);
            self.slots[i].retry = None;
        }
        if sound.rate != self.sound.rate {
            // no audio thread is left that uses the engine
            self.timer = None;
            let (engine, patch) = engine(sound.rate, self.shared.controls.clone());
            {
                let mut last = lock(&self.shared.patch);
                (*lock(&self.shared.engine), *last) = (engine, patch);
                self.shared.engines.fetch_add(1, Release);
            }
            self.timer = Some(Timer::start(self.shared.clone(), sound.rate));
        }
        self.sound = sound;
    }

    fn step(&mut self) {
        let layout = lock(&self.shared.layout).clone();
        if layout.sound != self.sound {
            self.set_sound(layout.sound);
        }
        let wants = layout.wants();
        let mut devices = platform::devices().unwrap_or_default();
        let before = self.defaults.clone();
        real_defaults(&mut devices, &mut self.defaults);
        if self.defaults != before {
            save_defaults(&self.defaults);
        }
        let devices = devices;
        for i in 0..self.slots.len() {
            let want = wants.iter().find(|(slot, _)| *slot == i).map(|(_, want)| want.clone());
            if self.slots[i].want != want {
                self.close(i);
                let name = want.as_ref().map_or_else(String::new, |w| label(w, &devices));
                self.slots[i] = Slot { want, name, ..Default::default() };
            }
            let slot = &mut self.slots[i];
            let Some(stream) = &mut slot.stream else { continue };
            let moved = match &slot.want {
                Some(Want::Source(_, Origin::Other(From::Device(d), _))) if d == "default" => {
                    Some(resolve(&devices, d, true))
                }
                Some(Want::Output(d)) if d == "default" => Some(resolve(&devices, d, false)),
                _ => None,
            };
            let moved = moved.is_some_and(|d| d.map(|d| &d.id).ok() != slot.device.as_ref());
            if let Some(problem) = stream.failure().or(moved.then(|| "the default device changed".into())) {
                self.close(i);
                let slot = &mut self.slots[i];
                slot.problem = Some(problem);
                // whatever it is, it may work again at once
                slot.retry = None;
            }
        }
        // after closing what's removed, and before opening what's new
        if self.version != layout.version || self.cables.is_some_and(|t| Instant::now() >= t) {
            self.set_cables(&layout);
            self.version = layout.version;
        }
        if self.master.is_none() {
            // an output that follows the clock can't become it while it runs
            let mut outputs = wants.iter().filter(|(_, want)| matches!(want, Want::Output(_)));
            if let Some((i, _)) = outputs.find(|(i, _)| self.slots[*i].stream.is_some()) {
                self.close(*i);
                self.slots[*i].retry = None;
            }
        }
        for (i, want) in wants {
            let slot = &self.slots[i];
            let due = slot.retry.is_none_or(|t| Instant::now() >= t);
            if slot.stream.is_none() && due {
                match self.open(i, &want, &devices) {
                    Ok(()) => {
                        self.slots[i].problem = None;
                        self.slots[i].opened += 1;
                    }
                    Err(e) => {
                        let ours = matches!(want, Want::Microphone(_) | Want::Source(_, Origin::Apps(_)));
                        if ours && self.cable_problem.is_none() {
                            // the driver may have been restarted without them
                            self.set_cables(&layout);
                        }
                        // why the device isn't there says more than that it isn't
                        self.slots[i].problem = self.cable_problem.clone().filter(|_| ours).or(Some(e));
                        self.slots[i].retry = Some(Instant::now() + RETRY);
                    }
                }
            }
        }
        while lock(&self.shared.patch).collect().is_some() {}
        self.report();
    }

    fn close(&mut self, i: usize) {
        let slot = &mut self.slots[i];
        slot.glitches += slot.glitches_now();
        let was_open = slot.stream.take().is_some();
        slot.link = None;
        slot.device = None;
        if self.master == Some(i) {
            self.master = None;
            self.shared.clock.store(0, Release);
        } else if was_open {
            // if the engine doesn't take it, the link just stays silent until it's replaced
            let mut patch = lock(&self.shared.patch);
            let _ = if i < SOURCES { patch.source(i, None) } else { patch.bus(i - SOURCES, None) };
        }
    }

    fn open(&mut self, i: usize, want: &Want, devices: &[Device]) -> Result<()> {
        let sound = self.sound;
        let busy = |e| format!("the mixer isn't running: {e:?}");
        match want {
            Want::Source(input, origin) => {
                let mut receiver = None;
                let make = |rate: u32| -> InputFn {
                    let (mut sender, r) = link(rate, sound.rate);
                    receiver = Some(r);
                    Box::new(move |frames, now| sender.push(frames.iter().copied(), now))
                };
                let mut device = None;
                let (name, stream) = match origin {
                    Origin::Other(From::Device(d), _) => {
                        let d = resolve(devices, d, true)?;
                        device = Some(d.id.clone());
                        (d.name.clone(), platform::open_input(&d.id, sound, make)?)
                    }
                    Origin::Other(From::App(app), direct) => {
                        (label(want, devices), platform::open_app(app, !direct, sound, make)?)
                    }
                    Origin::Other(From::Tone(hz), _) => (label(want, devices), clock::tone(*hz, sound.rate, make)),
                    Origin::Apps(id) => (label(want, devices), platform::open_virtual_output(id, sound, make)?),
                    Origin::Other(From::Output, _) => return Err("it has no virtual device".into()),
                };
                let receiver = receiver.ok_or("the device didn't start")?;
                self.slots[i].link = Some(receiver.stats());
                lock(&self.shared.patch).source(i, Some((*input, receiver))).map_err(busy)?;
                let slot = &mut self.slots[i];
                (slot.name, slot.device, slot.stream) = (name, device, Some(stream));
            }
            Want::Output(d) => {
                let bus = i - SOURCES;
                let device = resolve(devices, d, false)?;
                let stream = if self.master.is_none() {
                    self.generation += 1;
                    let (shared, generation) = (self.shared.clone(), self.generation);
                    let stream = platform::open_output(&device.id, sound, move |rate| {
                        let mut master = Master::new(sound.rate, rate);
                        Box::new(move |out, now| {
                            // the timer stops when the device really runs
                            shared.clock.store(generation, Release);
                            match shared.engine.try_lock() {
                                Ok(mut engine) => master.render(&mut engine, Some(bus), out, now),
                                Err(_) => out.fill([0.0; 2]),
                            }
                        })
                    });
                    // it may have run before it failed
                    let stream = stream.inspect_err(|_| self.shared.clock.store(0, Release))?;
                    self.master = Some(i);
                    stream
                } else {
                    self.open_follower(i, |make| platform::open_output(&device.id, sound, make))?
                };
                let slot = &mut self.slots[i];
                (slot.name, slot.device, slot.stream) = (device.name.clone(), Some(device.id.clone()), Some(stream));
            }
            Want::Microphone(id) => {
                let stream = self.open_follower(i, |make| platform::open_virtual_microphone(id, sound, make))?;
                let slot = &mut self.slots[i];
                slot.stream = Some(stream);
            }
        }
        Ok(())
    }

    /// Opens an output that has its own clock.
    fn open_follower(
        &mut self,
        i: usize,
        open: impl FnOnce(Box<dyn FnOnce(u32) -> crate::OutputFn + '_>) -> Result<Stream>,
    ) -> Result<Stream> {
        let mut sender = None;
        let engine_rate = self.sound.rate;
        let stream = open(Box::new(|rate| {
            let (s, mut receiver) = link(engine_rate, rate);
            sender = Some(s);
            Box::new(move |out, now| receiver.pull(out, now))
        }))?;
        let sender = sender.ok_or("the device didn't start")?;
        self.slots[i].link = Some(sender.stats());
        let patched = lock(&self.shared.patch).bus(i - SOURCES, Some(sender));
        patched.map_err(|e| format!("the mixer isn't running: {e:?}"))?;
        Ok(stream)
    }

    fn report(&self) {
        let one = |i: usize| {
            let slot = &self.slots[i];
            let (stream, link) = (slot.stream.as_ref(), slot.link.as_ref());
            let rate = stream.map_or(0, |s| s.rate);
            let link_rate = if i < SOURCES { rate } else { self.sound.rate };
            SlotStatus {
                unused: slot.want.is_none(),
                name: slot.name.clone(),
                problem: slot.problem.clone(),
                rate,
                block: stream.map_or(0, |s| s.block),
                blocks: stream.map_or([0; 2], |s| s.blocks),
                frames: stream.map_or(0, |s| s.activity.frames.load(Relaxed)),
                silent: i < SOURCES && stream.is_some_and(|s| !s.activity.heard.load(Relaxed)),
                glitches: slot.glitches + slot.glitches_now(),
                drift_ppm: link.map_or(0.0, |l| l.drift_ppm()),
                delay_ms: link.map_or(0.0, |l| l.delay() / link_rate.max(1) as f64 * 1e3),
                opened: slot.opened,
            }
        };
        *lock(&self.shared.status) = Status {
            sources: (0..SOURCES).map(one).collect(),
            buses: (SOURCES..SOURCES + BUSES).map(one).collect(),
            master: self.master.map(|m| m - SOURCES),
            cables: self.cable_problem.clone(),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, own: bool, default: bool) -> Device {
        Device {
            id: id.into(),
            name: format!("{id} name"),
            inputs: 0,
            outputs: 2,
            rate: 48_000,
            default_input: false,
            default_output: default,
            own,
            built_in: false,
        }
    }
    fn default(devices: &[Device]) -> Result<&str> {
        resolve(devices, "default", false).map(|d| d.id.as_str())
    }

    #[test]
    fn default_never_means_our_own_output() {
        let mut last = [None, None];
        let mut now = [device("speakers", false, true), device("busmix", true, false)];
        real_defaults(&mut now, &mut last);
        assert_eq!(default(&now), Ok("speakers"));
        // ours becomes the default: keep the speakers
        let mut now = [device("speakers", false, false), device("busmix", true, true), device("tv", false, false)];
        real_defaults(&mut now, &mut last);
        assert_eq!(default(&now), Ok("speakers"));
        // the user chooses another real one
        let mut now = [device("speakers", false, false), device("busmix", true, false), device("tv", false, true)];
        real_defaults(&mut now, &mut last);
        assert_eq!(default(&now), Ok("tv"));
        // ours again, and the last real one is gone
        let mut now = [device("speakers", false, false), device("busmix", true, true)];
        real_defaults(&mut now, &mut last);
        assert!(default(&now).is_err());
        assert_eq!(resolve(&now, "speakers name", false).unwrap().id, "speakers");
        assert!(resolve(&now, "busmix", false).is_err());
        assert!(resolve(&now, "speakers", true).is_err(), "it has no inputs");
        // a built-in one stands in, but isn't remembered: the last one may come back
        now[0].default_output = false;
        now[1].default_output = true;
        now[0].built_in = true;
        real_defaults(&mut now, &mut last);
        assert_eq!(default(&now), Ok("speakers"));
        assert_eq!(last[1].as_deref(), Some("tv"));
    }

    /// On this computer's real devices, if the driver is installed.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_microphone_stands_in_for_ours() {
        let mut now = platform::devices().unwrap();
        let has_real = now.iter().any(|d| d.built_in && d.inputs > 0);
        let Some(ours) = now.iter().position(|d| d.own && d.inputs > 0).filter(|_| has_real) else { return };
        now.iter_mut().for_each(|d| d.default_input = false);
        now[ours].default_input = true;
        assert!(resolve(&now, "default", true).is_err());
        real_defaults(&mut now, &mut [None, None]);
        assert!(resolve(&now, "default", true).unwrap().built_in);
    }
}

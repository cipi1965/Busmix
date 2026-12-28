//! Runs a mixer: opens what the configuration names, and reopens whatever fails or comes back.

use crate::config::{Config, Input, Output, Source, Virtual, bus_index, bus_name};
use crate::stream::{InputFn, Stream};
use crate::{Device, PHYSICAL, RATE, Result, VIRTUAL, clock, files, platform};
use busmix_engine::{BUSES, Controls, Engine, INPUTS, LinkStats, Master, Patch, engine, link};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CHECK: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
enum Want {
    Input(Source, bool),
    Output(String),
    Microphone(usize),
}

/// What a slot is connected to and how it's doing.
#[derive(Clone, Debug, Default)]
pub struct SlotStatus {
    /// Nothing is assigned to it
    pub unused: bool,
    /// The device's or application's name
    pub name: String,
    /// Why it isn't running
    pub problem: Option<String>,
    pub rate: u32,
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

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub inputs: Vec<SlotStatus>,
    /// By bus
    pub buses: Vec<SlotStatus>,
    /// The bus whose device is the clock. Without one, the computer's own clock is used.
    pub master: Option<usize>,
}

struct Shared {
    wants: Mutex<[Option<Want>; INPUTS + BUSES]>,
    changed: Condvar,
    status: Mutex<Status>,
    stop: AtomicBool,
    engine: Mutex<Engine>,
    /// Which stream runs the engine: 0 is the timer
    clock: AtomicU64,
    controls: Arc<Controls>,
}

pub struct Session {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Session {
    pub fn start(config: &Config) -> Result<Self> {
        config.check()?;
        let controls = Arc::new(Controls::default());
        let (engine, patch) = engine(RATE, controls.clone());
        let shared = Arc::new(Shared {
            wants: Default::default(),
            changed: Condvar::new(),
            status: Mutex::new(Status {
                inputs: vec![SlotStatus::default(); INPUTS],
                buses: vec![SlotStatus::default(); BUSES],
                master: None,
            }),
            stop: AtomicBool::new(false),
            engine: Mutex::new(engine),
            clock: AtomicU64::new(0),
            controls,
        });
        let mut session = Self { shared: shared.clone(), threads: vec![] };
        for (i, input) in config.strips() {
            let strip = &session.controls().inputs[i];
            strip.level.set_db(input.gain);
            strip.level.mute.store(input.mute, Relaxed);
            strip.solo.store(input.solo, Relaxed);
            for name in &input.to {
                strip.route(bus_index(name)?, true);
            }
            session.set_input(i, Some((input.source.clone(), input.unmuted)));
        }
        for o in &config.outputs {
            let bus = bus_index(&o.bus)?;
            session.controls().buses[bus].level.set_db(o.gain);
            session.controls().buses[bus].level.mute.store(o.mute, Relaxed);
            session.set_output(bus, Some(o.device.clone()));
        }
        for m in &config.microphones {
            let bus = bus_index(&m.bus)?;
            session.controls().buses[bus].level.set_db(m.gain);
            session.controls().buses[bus].level.mute.store(m.mute, Relaxed);
            session.set_microphone(bus - PHYSICAL, true);
        }
        let spawn = |name: &str, f: fn(Arc<Shared>, Patch), patch| {
            let shared = shared.clone();
            std::thread::Builder::new().name(name.into()).spawn(move || f(shared, patch)).map_err(|e| e.to_string())
        };
        let supervisor = spawn("supervisor", |s, p| Supervisor::new(s, p).run(), patch)?;
        session.threads.push(supervisor);
        let timer = shared.clone();
        let timer = std::thread::Builder::new().name("timer".into()).spawn(move || run_timer(&timer));
        session.threads.push(timer.map_err(|e| e.to_string())?);
        Ok(session)
    }

    /// Faders, buttons and meters.
    pub fn controls(&self) -> &Arc<Controls> {
        &self.shared.controls
    }
    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }

    fn want(&self, slot: usize, want: Option<Want>) {
        lock(&self.shared.wants)[slot] = want;
        self.shared.changed.notify_all();
    }
    /// Changes an input's source; with `true`, an application is also still heard directly.
    pub fn set_input(&self, index: usize, source: Option<(Source, bool)>) {
        assert!(index < INPUTS);
        self.want(index, source.map(|(s, unmuted)| Want::Input(s, unmuted)));
    }
    /// Changes the device of bus A1 to A5 (0 to 4).
    pub fn set_output(&self, bus: usize, device: Option<String>) {
        assert!(bus < PHYSICAL);
        self.want(INPUTS + bus, device.map(Want::Output));
    }
    /// Creates or removes virtual microphone B1 to B3 (0 to 2).
    pub fn set_microphone(&self, n: usize, on: bool) {
        assert!(n < VIRTUAL);
        self.want(INPUTS + PHYSICAL + n, on.then_some(Want::Microphone(n)));
    }

    /// An input's source, and whether an application is also heard directly.
    pub fn input(&self, index: usize) -> Option<(Source, bool)> {
        match &lock(&self.shared.wants)[index] {
            Some(Want::Input(source, unmuted)) => Some((source.clone(), *unmuted)),
            _ => None,
        }
    }
    /// The device chosen for bus A1 to A5 (0 to 4).
    pub fn output(&self, bus: usize) -> Option<String> {
        match &lock(&self.shared.wants)[INPUTS + bus] {
            Some(Want::Output(device)) => Some(device.clone()),
            _ => None,
        }
    }
    pub fn microphone(&self, n: usize) -> bool {
        lock(&self.shared.wants)[INPUTS + PHYSICAL + n].is_some()
    }

    /// The setup as it is now, for saving.
    pub fn config(&self) -> Config {
        let (controls, wants) = (self.controls(), lock(&self.shared.wants).clone());
        let mut config = Config::default();
        // what a fader shows; exact values would never look tidy
        let round = |db: f32| (db * 10.0).round() / 10.0;
        let mut next = 0;
        for (i, (strip, want)) in controls.inputs.iter().zip(&wants).enumerate() {
            let Some(Want::Input(source, unmuted)) = want else { continue };
            let place = (i != next).then_some(i + 1);
            next = i + 1;
            config.inputs.push(Input {
                strip: place,
                source: source.clone(),
                unmuted: *unmuted,
                gain: round(strip.level.db()),
                mute: strip.level.mute.load(Relaxed),
                solo: strip.solo.load(Relaxed),
                to: (0..BUSES).filter(|b| strip.routed(*b)).map(bus_name).collect(),
            });
        }
        for (b, want) in wants[INPUTS..].iter().enumerate() {
            let level = &controls.buses[b].level;
            let (bus, gain, mute) = (bus_name(b), round(level.db()), level.mute.load(Relaxed));
            match want {
                Some(Want::Output(device)) => {
                    config.outputs.push(Output { bus, device: device.clone(), gain, mute });
                }
                Some(Want::Microphone(_)) => config.microphones.push(Virtual { bus, gain, mute }),
                _ => {}
            }
        }
        config
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stop.store(true, SeqCst);
        self.shared.changed.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Keeps the mixer going while no output is connected, so that virtual microphones still work.
fn run_timer(shared: &Shared) {
    const FRAMES: usize = RATE as usize / 100;
    let mut out = [[0.0; 2]; FRAMES];
    clock::every_block(FRAMES, &shared.stop, |now| {
        if shared.clock.load(Acquire) == 0
            && let Ok(mut engine) = shared.engine.try_lock()
        {
            engine.render(None, &mut out, now);
        }
    });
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
    patch: Patch,
    slots: [Slot; INPUTS + BUSES],
    master: Option<usize>,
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
        Want::Input(Source::Device(d), _) if d == "default" => "Default input".into(),
        Want::Output(d) if d == "default" => "Default output".into(),
        Want::Input(Source::Device(d), _) => device(d, true),
        Want::Output(d) => device(d, false),
        Want::Input(Source::App(app), _) => platform::app_name(app),
        Want::Input(Source::Virtual(n), _) => format!("Busmix In {n}"),
        Want::Input(Source::Tone(hz), _) => format!("{hz} Hz tone"),
        Want::Microphone(n) => format!("Busmix B{}", n + 1),
    }
}

impl Supervisor {
    fn new(shared: Arc<Shared>, patch: Patch) -> Self {
        Self { shared, patch, slots: Default::default(), master: None, generation: 0, defaults: load_defaults() }
    }

    fn run(mut self) {
        while !self.shared.stop.load(SeqCst) {
            self.step();
            let wants = lock(&self.shared.wants);
            let same = |w: &mut [Option<Want>; INPUTS + BUSES]| {
                w.iter().zip(&self.slots).all(|(w, s)| *w == s.want) && !self.shared.stop.load(SeqCst)
            };
            drop(self.shared.changed.wait_timeout_while(wants, CHECK, same));
        }
        (0..self.slots.len()).for_each(|i| self.close(i));
    }

    fn step(&mut self) {
        let wants = lock(&self.shared.wants).clone();
        let mut devices = platform::devices().unwrap_or_default();
        let before = self.defaults.clone();
        real_defaults(&mut devices, &mut self.defaults);
        if self.defaults != before {
            save_defaults(&self.defaults);
        }
        let devices = devices;
        for (i, want) in wants.into_iter().enumerate() {
            if self.slots[i].want != want {
                self.close(i);
                let name = want.as_ref().map_or_else(String::new, |w| label(w, &devices));
                self.slots[i] = Slot { want, name, ..Default::default() };
            }
            let slot = &mut self.slots[i];
            let Some(stream) = &mut slot.stream else { continue };
            let moved = match &slot.want {
                Some(Want::Input(Source::Device(d), _)) if d == "default" => Some(resolve(&devices, d, true)),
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
        if self.master.is_none() {
            // an output that follows the clock can't become it while it runs
            if let Some(b) = (0..PHYSICAL).find(|b| self.slots[INPUTS + b].stream.is_some()) {
                self.close(INPUTS + b);
                self.slots[INPUTS + b].retry = None;
            }
        }
        for i in (INPUTS..INPUTS + BUSES).chain(0..INPUTS) {
            let slot = &self.slots[i];
            let due = slot.retry.is_none_or(|t| Instant::now() >= t);
            if let (Some(want), None, true) = (slot.want.clone(), &slot.stream, due) {
                match self.open(i, &want, &devices) {
                    Ok(()) => {
                        self.slots[i].problem = None;
                        self.slots[i].opened += 1;
                    }
                    Err(e) => {
                        self.slots[i].problem = Some(e);
                        self.slots[i].retry = Some(Instant::now() + RETRY);
                    }
                }
            }
        }
        while self.patch.collect().is_some() {}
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
            let _ = if i < INPUTS { self.patch.input(i, None) } else { self.patch.bus(i - INPUTS, None) };
        }
    }

    fn open(&mut self, i: usize, want: &Want, devices: &[Device]) -> Result<()> {
        let busy = |e| format!("the mixer isn't running: {e:?}");
        match want {
            Want::Input(source, unmuted) => {
                let mut receiver = None;
                let make = |rate: u32| -> InputFn {
                    let (mut sender, r) = link(rate, RATE);
                    receiver = Some(r);
                    Box::new(move |frames, now| sender.push(frames.iter().copied(), now))
                };
                let mut device = None;
                let (name, stream) = match source {
                    Source::Device(d) => {
                        let d = resolve(devices, d, true)?;
                        device = Some(d.id.clone());
                        (d.name.clone(), platform::open_input(&d.id, make)?)
                    }
                    Source::App(app) => (label(want, devices), platform::open_app(app, !unmuted, make)?),
                    Source::Virtual(n) => (label(want, devices), platform::open_virtual_output(n - 1, make)?),
                    Source::Tone(hz) => (label(want, devices), clock::tone(*hz, make)),
                };
                let receiver = receiver.ok_or("the device didn't start")?;
                self.slots[i].link = Some(receiver.stats());
                self.patch.input(i, Some(receiver)).map_err(busy)?;
                let slot = &mut self.slots[i];
                (slot.name, slot.device, slot.stream) = (name, device, Some(stream));
            }
            Want::Output(d) => {
                let bus = i - INPUTS;
                let device = resolve(devices, d, false)?;
                let stream = if self.master.is_none() {
                    self.generation += 1;
                    let (shared, generation) = (self.shared.clone(), self.generation);
                    let stream = platform::open_output(&device.id, move |rate| {
                        let mut master = Master::new(RATE, rate);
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
                    self.open_follower(i, |make| platform::open_output(&device.id, make))?
                };
                let slot = &mut self.slots[i];
                (slot.name, slot.device, slot.stream) = (device.name.clone(), Some(device.id.clone()), Some(stream));
            }
            Want::Microphone(n) => {
                let stream = self.open_follower(i, |make| platform::open_virtual_microphone(*n, make))?;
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
        let stream = open(Box::new(|rate| {
            let (s, mut receiver) = link(RATE, rate);
            sender = Some(s);
            Box::new(move |out, now| receiver.pull(out, now))
        }))?;
        let sender = sender.ok_or("the device didn't start")?;
        self.slots[i].link = Some(sender.stats());
        let patched = self.patch.bus(i - INPUTS, Some(sender));
        patched.map_err(|e| format!("the mixer isn't running: {e:?}"))?;
        Ok(stream)
    }

    fn report(&self) {
        let one = |i: usize| {
            let slot = &self.slots[i];
            let (stream, link) = (slot.stream.as_ref(), slot.link.as_ref());
            let rate = stream.map_or(0, |s| s.rate);
            let link_rate = if i < INPUTS { rate } else { RATE };
            SlotStatus {
                unused: slot.want.is_none(),
                name: slot.name.clone(),
                problem: slot.problem.clone(),
                rate,
                frames: stream.map_or(0, |s| s.activity.frames.load(Relaxed)),
                silent: i < INPUTS && stream.is_some_and(|s| !s.activity.heard.load(Relaxed)),
                glitches: slot.glitches + slot.glitches_now(),
                drift_ppm: link.map_or(0.0, |l| l.drift_ppm()),
                delay_ms: link.map_or(0.0, |l| l.delay() / link_rate.max(1) as f64 * 1e3),
                opened: slot.opened,
            }
        };
        *lock(&self.shared.status) = Status {
            inputs: (0..INPUTS).map(one).collect(),
            buses: (INPUTS..INPUTS + BUSES).map(one).collect(),
            master: self.master.map(|m| m - INPUTS),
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
            rate: RATE,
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

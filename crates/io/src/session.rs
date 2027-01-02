//! Runs a mixer: opens what the configuration names, and reopens whatever fails or comes back.

mod apply;

use crate::catalog::{Catalog, Found};
use crate::config::{
    self, Bus, Config, Conversion, Crossing, Faders, From, Input, Sound, Source, check_name, new_id, outside,
};
use crate::control::{Control, MidiSettings};
use crate::files::{self, Only};
use crate::history::History;
use crate::loudness::{Measure, Meters};
use crate::plugins::{Event, Manager, PluginPlace, PluginStatus, Strip};
use crate::recorder::{Recorder, RecorderStatus, Recorders};
use crate::scenes::Scene;
use crate::stream::{Activity, InputFn, OutputFn, Shape, Stream};
use crate::{
    Cable, Compressor, Detour, Device, Ducking, Equalizer, Gate, Hears, Limiter, Listener, NoiseRemoval, Result,
    Routed, clock, midi, output, platform, sendspin, vban, volume,
};
use busmix_daw_link::{Name, Server};
use busmix_engine::{
    BUSES, Baton, Cell, Conductor, Controls, Converter, Downmix, Effects, Grid, INPUTS, Line as LagLine, LinkStats,
    Matrix, Measured, Mix, NOBODY, Patch, Player, Routes, SOURCES, STRIPS, Steps, Tap, direct, engine, link_wide,
    now_ns,
};
use busmix_sendspin::Role;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CHECK: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_secs(1);
/// How often to look while something is being handed over
const SOON: Duration = Duration::from_millis(10);
/// Until something that was opened beside what it replaces has filled its link
const WARM: Duration = Duration::from_millis(80);
/// How long both are open after that, as one fades into the other
const OVERLAP: Duration = Duration::from_millis(80);
/// How long a new main output with larger blocks may wait until links have room for them
const ROOM: Duration = Duration::from_secs(20);

/// Feeds for devices and the like: there are as many as sources and inserts. The engine's last one, and its last output,
/// are for DAWs.
const FEEDS: usize = SOURCES + STRIPS;
const OUTPUTS: usize = 3 * BUSES + STRIPS;
/// Those of the engine after them are for recorders, by bus.
pub(crate) const FILES: usize = OUTPUTS;
/// Sources, buses, what buses are in DAWs, for Sendspin servers and as VBAN streams, and both ends of the inserts of all
/// strips
const DAWS: usize = SOURCES + BUSES;
const OFFERS: usize = DAWS + BUSES;
const STREAMS: usize = OFFERS + BUSES;
const SENDS: usize = STREAMS + BUSES;
const RETURNS: usize = SENDS + STRIPS;
const SLOTS: usize = RETURNS + STRIPS;

/// Whether a slot brings sound in.
fn brings(slot: usize) -> bool {
    !(SOURCES..RETURNS).contains(&slot)
}

/// Whether applications can be given a bus as their microphone
const HEARS: bool = platform::HEARS || cfg!(test);

/// Music programs reach inserts through the mixer's own ASIO device, and elsewhere through two virtual ones.
const ASIO: bool = cfg!(windows);

/// An input. `index` is its place in [`Controls`], which stays the same until it's removed.
#[derive(Clone, Debug, PartialEq)]
pub struct InputPlace {
    pub index: usize,
    pub id: String,
    /// For controllers, among the inputs
    pub number: u32,
    pub name: String,
    /// 2, 4, 6 or 8
    pub channels: usize,
    pub sources: Vec<SourcePlace>,
    pub detour: DetourPlace,
    /// In the order the sound goes through them
    pub plugins: Vec<PluginPlace>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourcePlace {
    pub index: usize,
    pub from: From,
    /// Which channels of its device, counted from 1. Without any, the usual ones.
    pub channels: Vec<usize>,
    /// An application is also heard directly
    pub direct: bool,
    /// How long after it was sent a VBAN stream is played, in milliseconds
    pub delay: u32,
}

/// What a strip's insert is connected to. The rest of it is in [`Controls`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DetourPlace {
    /// Both ends are in music programs
    pub daw: bool,
    /// The device it goes out to, and which of its channels, counted from 1
    pub output: Option<String>,
    pub outputs: Vec<usize>,
    pub input: Option<String>,
    pub inputs: Vec<usize>,
}

impl InputPlace {
    /// Whether applications see it as an output
    pub fn is_output(&self) -> bool {
        self.sources.iter().any(|s| s.from == From::Output)
    }
}

impl DetourPlace {
    fn of(detour: &Detour) -> Self {
        let Detour { daw, output, outputs, input, inputs, .. } = detour.clone();
        Self { daw, output, outputs, input, inputs }
    }
    /// Something should come back
    pub fn returns(&self) -> bool {
        self.daw || self.input.is_some()
    }
    pub fn is_empty(&self) -> bool {
        !self.returns() && self.output.is_none()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Goes {
    /// To a device, by its ID or name, or `default`
    Device(String),
    /// To other buses, and to applications if it's a microphone, and to music programs
    Virtual { microphone: bool, daw: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct BusPlace {
    pub index: usize,
    pub id: String,
    /// For controllers, among those of its kind
    pub number: u32,
    pub name: String,
    /// 2, 4, 6 or 8
    pub channels: usize,
    pub goes: Goes,
    /// The applications that record it instead of a microphone
    pub heard_by: Vec<String>,
    /// It's recorded into files. Then it goes nowhere else but to other buses.
    pub recorder: Option<Recorder>,
    /// Which channels of its device, counted from 1. Without any, the usual ones.
    pub outputs: Vec<usize>,
    /// Sendspin servers can also play it elsewhere
    pub sendspin: bool,
    /// Where it's sent with VBAN
    pub vban: vban::Sent,
    /// Its fader is the volume of its device too
    pub device_volume: bool,
    pub detour: DetourPlace,
    pub plugins: Vec<PluginPlace>,
}

/// What there is, in the order it's shown. Levels and routes are in [`Controls`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub sound: Sound,
    /// The buffers of devices that have their own, by the devices' IDs
    pub buffers: BTreeMap<String, u32>,
    /// The bus that was chosen as the main output, or none for the first one that's connected
    pub main: Option<usize>,
    /// The microphone for all applications that don't record a bus, or none for the default input (Mac)
    pub microphone: Option<String>,
    /// The ID of the input that was chosen as the system's output. See [`Layout::kept_output`].
    pub output: Option<String>,
    /// The bus that the system's volume buttons control meanwhile, or none for the main output
    pub volume_buttons: Option<usize>,
    pub inputs: Vec<InputPlace>,
    pub buses: Vec<BusPlace>,
    /// Where VBAN streams come in
    pub vban_port: u16,
    pub scenes: Vec<Arc<Scene>>,
    /// What keys and MIDI devices do
    pub controls: Vec<Control>,
    pub midi: MidiSettings,
    /// Goes up with each change
    pub version: u64,
}

impl Strip {
    pub fn effects(self, controls: &Controls) -> &Effects {
        match self {
            Strip::Input(index) => &controls.inputs[index].effects,
            Strip::Bus(index) => &controls.buses[index].effects,
        }
    }
    pub fn loudness(self, controls: &Controls) -> &Steps {
        match self {
            Strip::Input(index) => &controls.inputs[index].loudness,
            Strip::Bus(index) => &controls.buses[index].loudness,
        }
    }
    pub fn detour(self, controls: &Controls) -> &busmix_engine::Detour {
        match self {
            Strip::Input(index) => &controls.inputs[index].detour,
            Strip::Bus(index) => &controls.buses[index].detour,
        }
    }
    /// Its place among all, as in [`Status::sends`]
    pub fn place(self) -> usize {
        match self {
            Strip::Input(index) => index,
            Strip::Bus(index) => INPUTS + index,
        }
    }
    pub fn routes(self, controls: &Controls) -> &Routes {
        match self {
            Strip::Input(index) => &controls.inputs[index].routes,
            Strip::Bus(index) => &controls.buses[index].routes,
        }
    }
}

impl BusPlace {
    /// Whether it needs a virtual microphone, be it for all applications or only for its own
    fn is_microphone(&self) -> bool {
        match self.goes {
            Goes::Virtual { microphone, .. } => microphone || (HEARS && !self.heard_by.is_empty()),
            Goes::Device(_) => false,
        }
    }
    /// That's only for its own applications, and others aren't meant to use it
    fn is_private(&self) -> bool {
        self.is_microphone() && !matches!(self.goes, Goes::Virtual { microphone: true, .. })
    }
}

impl Goes {
    fn of(bus: &Bus) -> Self {
        match &bus.device {
            Some(device) => Goes::Device(device.clone()),
            None => Goes::Virtual { microphone: bus.microphone, daw: bus.daw },
        }
    }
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

    /// 0 if the strip is gone
    pub fn channels(&self, strip: Strip) -> usize {
        match strip {
            Strip::Input(index) => self.input(index).map_or(0, |i| i.channels),
            Strip::Bus(index) => self.bus(index).map_or(0, |b| b.channels),
        }
    }
    fn has(&self, strip: Strip) -> bool {
        match strip {
            Strip::Input(index) => self.input(index).is_some(),
            Strip::Bus(index) => self.bus(index).is_some(),
        }
    }
    pub fn plugins(&self, strip: Strip) -> &[PluginPlace] {
        match strip {
            Strip::Input(index) => self.input(index).map_or(&[], |i| &i.plugins),
            Strip::Bus(index) => self.bus(index).map_or(&[], |b| &b.plugins),
        }
    }
    pub fn detour(&self, strip: Strip) -> Option<&DetourPlace> {
        match strip {
            Strip::Input(index) => self.input(index).map(|i| &i.detour),
            Strip::Bus(index) => self.bus(index).map(|b| &b.detour),
        }
    }
    /// The strips with an insert that can work, with their IDs and names.
    fn detours(&self) -> impl Iterator<Item = (Strip, &str, &str, &DetourPlace)> {
        let inputs = self.inputs.iter().filter(|i| i.channels <= 2);
        let buses = self.buses.iter().filter(|b| b.channels <= 2);
        let inputs = inputs.map(|i| (Strip::Input(i.index), i.id.as_str(), i.name.as_str(), &i.detour));
        inputs.chain(buses.map(|b| (Strip::Bus(b.index), b.id.as_str(), b.name.as_str(), &b.detour)))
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

    /// How a strip's channels go into those of a bus now.
    pub fn grid(&self, controls: &Controls, from: Strip, to: usize) -> Grid {
        from.routes(controls).grid(to).unwrap_or_else(|| self.usual_grid(controls, from, to))
    }
    fn usual_grid(&self, controls: &Controls, from: Strip, to: usize) -> Grid {
        from.routes(controls).mix(to).grid(self.channels(from), self.channels(Strip::Bus(to)))
    }
    /// Which levels for fewer channels it has, if it's one of those
    pub fn downmix(&self, controls: &Controls, from: Strip, to: usize) -> Option<Downmix> {
        let (now, widths) = (self.grid(controls, from, to), (self.channels(from), self.channels(Strip::Bus(to))));
        let same = |d: &Downmix| config::crossings(&d.grid(widths.0, widths.1)) == config::crossings(&now);
        Downmix::ALL.into_iter().find(same)
    }
    /// The same for a bus and its device
    pub fn output_downmix(&self, controls: &Controls, bus: usize, usual: &[usize]) -> Option<Downmix> {
        let now = self.matrix(controls, bus, usual);
        Downmix::ALL.into_iter().find(|d| self.output_levels(bus, usual, *d).sounds_like(&now))
    }
    /// The outputs of a bus that nobody has changed by hand, counted from 1
    pub fn outputs<'a>(&'a self, bus: usize, usual: &'a [usize]) -> &'a [usize] {
        self.bus(bus).map(|b| &b.outputs[..]).filter(|o| !o.is_empty()).unwrap_or(usual)
    }
    fn output_levels(&self, bus: usize, usual: &[usize], levels: Downmix) -> Matrix {
        if levels == Downmix::Film {
            return self.usual_matrix(bus, usual);
        }
        let outputs: Vec<_> = self.outputs(bus, usual).iter().map(|c| c - 1).collect();
        Matrix::of(&levels.grid(self.channels(Strip::Bus(bus)), outputs.len()), &outputs)
    }
    pub fn set_output_downmix(&self, controls: &Controls, bus: usize, usual: &[usize], levels: Downmix) {
        let matrix = (levels != Downmix::Film).then(|| self.output_levels(bus, usual, levels));
        controls.buses[bus].outputs.set(matrix);
    }
    /// Changes a crossing, with both channels counted from 0. A grid that's as at first isn't kept as a changed one.
    pub fn set_cell(&self, controls: &Controls, from: Strip, to: usize, (i, j): (usize, usize), cell: Cell) {
        let mut now = self.grid(controls, from, to);
        now.set(i, j, cell);
        let usual = self.usual_grid(controls, from, to);
        let same = config::crossings(&now) == config::crossings(&usual);
        from.routes(controls).set_grid(to, (!same).then_some(now));
    }

    /// How the channels of a bus go into those of its device now. `usual` are those it uses if nobody changed that,
    /// counted from 1: [`SlotStatus::using`].
    pub fn matrix(&self, controls: &Controls, bus: usize, usual: &[usize]) -> Matrix {
        controls.buses[bus].outputs.get().unwrap_or_else(|| self.usual_matrix(bus, usual))
    }
    fn usual_matrix(&self, bus: usize, usual: &[usize]) -> Matrix {
        let chosen = self.outputs(bus, usual);
        Matrix::usual(self.channels(Strip::Bus(bus)), &chosen.iter().map(|c| c - 1).collect::<Vec<_>>())
    }
    /// Changes a crossing of that, with both channels counted from 0. One that's as at first isn't kept as a changed one.
    pub fn set_output_cell(&self, controls: &Controls, bus: usize, usual: &[usize], at: (usize, usize), cell: Cell) {
        let mut now = self.matrix(controls, bus, usual);
        now.set(at.0, at.1, cell);
        let same = now.sounds_like(&self.usual_matrix(bus, usual));
        controls.buses[bus].outputs.set((!same).then_some(now));
    }

    /// A name nothing else has: this one, or with a number after it.
    pub fn free_name(&self, name: &str) -> String {
        let taken =
            |n: &str| self.inputs.iter().map(|i| &i.name).chain(self.buses.iter().map(|b| &b.name)).any(|x| x == n);
        let numbered = (2..).map(|n| format!("{name} {n}"));
        std::iter::once(name.to_owned()).chain(numbered).find(|n| !taken(n)).unwrap_or_default()
    }

    /// The applications that play to the virtual output of their input, which then needs one. An application has only
    /// one output, so what other inputs want of it is recorded.
    fn shared(&self, can: impl Fn(&str) -> bool) -> Vec<Routed> {
        let mut shared: Vec<Routed> = vec![];
        for input in &self.inputs {
            for s in input.sources.iter().filter(|s| !s.direct) {
                if let From::App(app) = &s.from
                    && !shared.iter().any(|x| x.app.eq_ignore_ascii_case(app))
                    && can(app)
                {
                    shared.push(Routed { app: app.clone(), cable: input.id.clone(), source: s.index });
                }
            }
        }
        shared
    }
    /// The inputs with a virtual output that's only for those
    fn hidden<'a>(&'a self, shared: &'a [Routed]) -> impl Iterator<Item = &'a InputPlace> {
        self.inputs.iter().filter(move |i| !i.is_output() && shared.iter().any(|s| s.cable == i.id))
    }

    /// The input whose virtual output is kept as the system's output
    pub fn kept_output(&self) -> Option<&InputPlace> {
        self.inputs.iter().find(|i| self.output.as_ref() == Some(&i.id) && i.is_output())
    }

    /// Which applications record which bus
    fn hearing(&self) -> Vec<Hears> {
        let buses = self.buses.iter().filter(|b| HEARS && !b.goes.is_physical());
        buses.flat_map(|b| b.heard_by.iter().map(|a| Hears { app: a.clone(), cable: b.id.clone() })).collect()
    }

    fn cables(&self, shared: &[Routed]) -> Vec<Cable> {
        let outputs = self.inputs.iter().filter(|i| i.is_output());
        let kept = self.kept_output().map(|i| &i.id);
        let outputs = outputs.chain(self.hidden(shared));
        let outputs = outputs.map(|i| Cable {
            id: i.id.clone(),
            name: i.name.clone(),
            microphone: false,
            channels: outside(i.channels),
            hidden: false,
            volume: kept == Some(&i.id),
        });
        let microphones = self.buses.iter().filter(|b| b.is_microphone());
        let microphones = microphones.map(|b| Cable {
            id: b.id.clone(),
            name: b.name.clone(),
            microphone: true,
            channels: outside(b.channels),
            hidden: b.is_private(),
            volume: false,
        });
        let detours = self.detours().filter(|(.., d)| d.daw && !ASIO).flat_map(|(_, id, name, _)| {
            [(config::SEND, "send", true), (config::RETURN, "return", false)].map(|(end, what, microphone)| Cable {
                id: format!("{id}{end}"),
                name: end_name(name, what),
                microphone,
                channels: 2,
                hidden: false,
                volume: false,
            })
        });
        microphones.chain(outputs).chain(detours).collect()
    }

    /// What has to be connected to which slot, most important first.
    fn wants(&self, shared: &[Routed]) -> Vec<(usize, Want)> {
        let buses = self.buses.iter().filter_map(|b| {
            let what = match &b.goes {
                Goes::Device(device) => What::Output(device.clone()),
                _ if b.is_microphone() => What::Microphone(b.id.clone()),
                Goes::Virtual { .. } => return None,
            };
            let want = Want { what, strip: b.index, width: outside(b.channels), channels: b.outputs.clone() };
            Some((SOURCES + b.index, want))
        });
        let offers = self.buses.iter().filter(|b| b.sendspin).map(|b| {
            let what = What::Sendspin(b.id.clone(), Role::Source);
            (OFFERS + b.index, Want { what, strip: b.index, width: outside(b.channels), channels: vec![] })
        });
        let streams = self.buses.iter().filter(|b| b.vban.sends()).map(|b| {
            let what = What::Vban(b.id.clone());
            (STREAMS + b.index, Want { what, strip: b.index, width: outside(b.channels), channels: vec![] })
        });
        let [outputs, inputs] = self.daw_places();
        let sends = inputs.clone();
        let places = move |all: &[(usize, usize)], slot: usize, width: usize| -> Vec<usize> {
            let first = all.iter().find(|(s, _)| *s == slot).map_or(0, |(_, first)| *first);
            (first + 1..=first + width).collect()
        };
        let daws = self.buses.iter().filter(|b| matches!(b.goes, Goes::Virtual { daw: true, .. })).map(move |b| {
            let slot = DAWS + b.index;
            let channels = places(&inputs, slot, outside(b.channels));
            (slot, Want { what: What::Daw, strip: b.index, width: outside(b.channels), channels })
        });
        let detours = self.detours().flat_map(|(strip, id, _, d)| {
            let slots = [SENDS, RETURNS].map(|first| first + strip.place());
            let [out, back] = match d.daw {
                true if ASIO => [(&sends, slots[0]), (&outputs, slots[1])]
                    .map(|(all, slot)| Some((What::Daw, places(all, slot, 2)))),
                true => [
                    Some((What::Microphone(format!("{id}{}", config::SEND)), vec![])),
                    Some((What::Apps(format!("{id}{}", config::RETURN)), vec![])),
                ],
                false => [
                    d.output.as_ref().map(|o| (What::Output(o.clone()), d.outputs.clone())),
                    d.input.as_ref().map(|i| (What::Source(From::Device(i.clone()), false), d.inputs.clone())),
                ],
            };
            let want = move |(what, channels)| Want { what, strip: strip.place(), width: 2, channels };
            let ends = slots.into_iter().zip([out, back]);
            ends.filter_map(move |(slot, end)| Some((slot, want(end?)))).collect::<Vec<_>>()
        });
        let detours: Vec<_> = detours.collect();
        let sources = self.inputs.iter().flat_map(|i| {
            let outputs = &outputs;
            i.sources.iter().map(move |s| {
                let what = match &s.from {
                    From::Output => What::Apps(i.id.clone()),
                    From::Sendspin => What::Sendspin(i.id.clone(), Role::Player),
                    From::Daw => {
                        let channels = places(outputs, i.index, outside(i.channels));
                        return (
                            s.index,
                            Want { what: What::Daw, strip: i.index, width: outside(i.channels), channels },
                        );
                    }
                    From::App(app) if shared.iter().any(|x| x.source == s.index) => {
                        What::Shared(app.clone(), i.id.clone())
                    }
                    from => What::Source(from.clone(), s.direct),
                };
                (s.index, Want { what, strip: i.index, width: outside(i.channels), channels: s.channels.clone() })
            })
        });
        let sources: Vec<_> = sources.collect();
        // what the applications of an input play together is no source of the layout, so it gets a free place
        let used = |n: &usize| sources.iter().any(|(s, _)| s == n);
        let free = (0..SOURCES).rev().filter(|n| !used(n));
        let hidden = self.hidden(shared).zip(free).map(|(i, place)| {
            (
                place,
                Want { what: What::Apps(i.id.clone()), strip: i.index, width: outside(i.channels), channels: vec![] },
            )
        });
        let hidden: Vec<_> = hidden.collect();
        buses.chain(daws).chain(sources).chain(hidden).chain(offers).chain(streams).chain(detours).collect()
    }

    /// The strips that are Sendspin devices, with their IDs
    pub fn sendspins(&self) -> impl Iterator<Item = (Strip, &str)> {
        let players = self.inputs.iter().filter(|i| i.sources.iter().any(|s| s.from == From::Sendspin));
        let players = players.map(|i| (Strip::Input(i.index), i.id.as_str()));
        players.chain(self.buses.iter().filter(|b| b.sendspin).map(|b| (Strip::Bus(b.index), b.id.as_str())))
    }
    /// What servers see of those
    fn offered(&self) -> Vec<sendspin::Wanted> {
        let one =
            |id: &str, name: &str, role, source| sendspin::Wanted { id: id.into(), name: name.into(), role, source };
        let players = self.inputs.iter().filter_map(|i| {
            let source = i.sources.iter().find(|s| s.from == From::Sendspin)?;
            Some(one(&i.id, &i.name, Role::Player, source.index))
        });
        let sources = self.buses.iter().filter(|b| b.sendspin);
        players.chain(sources.map(|b| one(&b.id, &b.name, Role::Source, usize::MAX))).collect()
    }

    /// The slots that music programs play to, and those they record from, with their names and how many channels they have.
    fn daws(&self) -> [Vec<(usize, String, usize)>; 2] {
        let inputs = self.inputs.iter().filter(|i| i.sources.iter().any(|s| s.from == From::Daw));
        let buses = self.buses.iter().filter(|b| matches!(b.goes, Goes::Virtual { daw: true, .. }));
        // an input is known by its own place, as it can have only one such source
        let mut all = [
            inputs.map(|i| (i.index, i.name.clone(), outside(i.channels))).collect::<Vec<_>>(),
            buses.map(|b| (DAWS + b.index, b.name.clone(), outside(b.channels))).collect(),
        ];
        for (strip, _, name, _) in self.detours().filter(|(.., d)| d.daw && ASIO) {
            all[0].push((RETURNS + strip.place(), end_name(name, "return"), 2));
            all[1].push((SENDS + strip.place(), end_name(name, "send"), 2));
        }
        all
    }
    /// Where the channels of each of those begin, counted from 0
    fn daw_places(&self) -> [Vec<(usize, usize)>; 2] {
        self.daws().map(|strips| {
            let mut next = 0;
            let place = |(index, _, channels): (usize, String, usize)| {
                next += channels;
                (index, next - channels)
            };
            strips.into_iter().map(place).collect()
        })
    }
    fn daw_names(&self) -> [Vec<Name>; 2] {
        self.daws().map(|strips| {
            let names = |(_, strip, channels): (usize, String, usize)| {
                (1..=channels as u32).map(move |number| Name { strip: strip.clone(), number })
            };
            strips.into_iter().flat_map(names).collect()
        })
    }
}

/// What music programs call an end of a strip's insert.
fn end_name(strip: &str, what: &str) -> String {
    // there's room for 64 characters
    format!("{} {what}", strip.chars().take(56).collect::<String>())
}

/// What a source or a bus is to be connected to.
#[derive(Clone, Debug, PartialEq)]
enum What {
    /// With whether an application is also heard directly
    Source(From, bool),
    /// What applications play to the virtual output with this ID
    Apps(String),
    /// An application that plays to that one, too: it's in what comes from there
    Shared(String, String),
    Output(String),
    /// With its ID
    Microphone(String),
    /// The mixer's own ASIO device. The wanted channels are always given.
    Daw,
    /// Servers play to a strip with this ID, or record it
    Sendspin(String, Role),
    /// The bus with this ID is sent
    Vban(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Want {
    what: What,
    /// The input a source is for, or the bus
    strip: usize,
    /// The channels of that
    width: usize,
    /// Those of the device, if not the usual ones
    channels: Vec<usize>,
}

/// What a source or bus is connected to and how it's doing.
#[derive(Clone, Debug, Default)]
pub struct SlotStatus {
    /// There is nothing to connect it to
    pub unused: bool,
    /// The ID of the device, also if that doesn't run now
    pub device: Option<String>,
    /// The device's or application's name
    pub name: String,
    /// Why it isn't running
    pub problem: Option<String>,
    pub rate: u32,
    /// How many channels the device has, and which of them are used, counted from 1
    pub channels: usize,
    pub using: Vec<usize>,
    /// The device's own two for stereo, counted from 0
    pub stereo: [usize; 2],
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
    /// Both ends of the inserts of inputs, then of buses
    pub sends: Vec<SlotStatus>,
    pub returns: Vec<SlotStatus>,
    /// The bus whose device is the clock, or is about to be. Without one, the computer's own clock is used.
    pub master: Option<usize>,
    /// Why the virtual devices aren't as they should be
    pub cables: Option<String>,
    /// How many music programs use the mixer's ASIO device, and how often their sound came too late
    pub daws: (usize, u64),
}

pub(crate) struct Shared {
    pub layout: Mutex<Layout>,
    changed: Condvar,
    status: Mutex<Status>,
    stop: AtomicBool,
    conductor: Arc<Mutex<Conductor>>,
    /// Which opening runs the engine: [`NOBODY`] is the timer
    baton: Arc<Baton>,
    /// The system says that devices or applications came or went
    nudged: AtomicBool,
    pub patch: Mutex<Patch>,
    /// Goes up when there's another engine, which has none of what the last one was given
    pub engines: AtomicU64,
    /// By key, as text
    pub plugin_states: Mutex<HashMap<u64, String>>,
    pub plugin_status: Mutex<PluginStatus>,
    /// What the main output reports, and how long the sound takes to get to it from the engine, in nanoseconds
    main: Mutex<Option<(Arc<Activity>, f64)>>,
    /// See [`Session::listeners`]
    listeners: Mutex<Vec<Listener>>,
    pub output: output::Kept,
    sendspin: sendspin::Devices,
    vban: Arc<vban::Network>,
    controls: Arc<Controls>,
    /// The volume of each bus's device in percent, if its fader is that
    volumes: Mutex<[Option<u32>; BUSES]>,
    /// Whether devices that say they have a volume really do, by their IDs
    turns: Mutex<HashMap<String, bool>>,
    /// To be locked before the layout and the patch
    recorders: Mutex<Recorders>,
    loudness: Mutex<Meters>,
    /// Levels on their way, after a scene was chosen
    fades: Mutex<Vec<apply::Fade>>,
    history: Mutex<History>,
}

impl Shared {
    pub(crate) fn controls(&self) -> &Controls {
        &self.controls
    }
    pub(crate) fn stops(&self) -> bool {
        self.stop.load(SeqCst)
    }
    /// The bus that's the main output now
    pub(crate) fn master(&self) -> Option<usize> {
        lock(&self.status).master
    }
    /// Lets the supervisor look at once.
    pub(crate) fn nudge(&self) {
        self.nudged.store(true, SeqCst);
        // not between looking at that and waiting
        drop(lock(&self.layout));
        self.changed.notify_all();
    }
    /// The ID of the device a physical bus has now
    pub(crate) fn device_of(&self, bus: usize) -> Option<String> {
        lock(&self.status).buses[bus].device.clone()
    }
    /// The volume of a device. Whether it has one is found out only once.
    pub(crate) fn dial(&self, id: &str) -> Result<platform::Dial> {
        let dial = platform::Dial::open(id)?;
        let mut turns = lock(&self.turns);
        let known = turns.get(id).copied();
        let works = known.or_else(|| volume::turns(&dial)).ok_or("Not open")?;
        turns.insert(id.to_owned(), works);
        if works { Ok(dial) } else { Err(volume::NONE.into()) }
    }
    pub(crate) fn show_volume(&self, bus: usize, percent: Option<u32>) {
        lock(&self.volumes)[bus] = percent;
    }
    /// How long after it's mixed the main output's sound is heard, in nanoseconds. None while that's just starting.
    fn heard_in(&self) -> Option<f64> {
        let main = lock(&self.main);
        let Some((activity, before)) = main.as_ref() else { return Some(0.0) };
        (activity.frames.load(Relaxed) > 0).then(|| activity.ahead() + before)
    }
}

pub struct Session {
    shared: Arc<Shared>,
    events: Sender<Event>,
    catalog: Catalog,
    next_key: AtomicU64,
    threads: Vec<JoinHandle<()>>,
    pub(crate) midi: midi::Devices,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn free(used: impl Iterator<Item = usize> + Clone, most: usize, what: &str) -> Result<usize> {
    (0..most).find(|i| !used.clone().any(|u| u == *i)).ok_or(format!("there can be {most} {what}"))
}

fn set_routes(
    routes: &Routes,
    levels: &BTreeMap<String, f32>,
    (grids, mixes): (&BTreeMap<String, Vec<Crossing>>, &BTreeMap<String, Conversion>),
    layout: &Layout,
) {
    for bus in &layout.buses {
        if let Some(db) = levels.get(&bus.id) {
            routes.set_db(bus.index, *db);
        }
        if let Some(conversion) = mixes.get(&bus.id) {
            routes.set_mix(bus.index, conversion.mix());
            routes.set_centre(bus.index, conversion.centre);
        }
        if let Some(crossings) = grids.get(&bus.id) {
            routes.set_grid(bus.index, Some(config::grid(crossings)));
        }
    }
}

impl Session {
    /// Without `only`, the virtual devices stay as they are, and only those that are there already work.
    pub fn start(config: &Config, only: Option<Only>) -> Result<Self> {
        config.check()?;
        let controls = Arc::new(Controls::default());
        controls.set_most(config.faders.most);
        let (engine, patch) = engine(config.sound.rate, controls.clone());
        let baton = Arc::new(Baton::default());
        let conductor = Conductor::new(engine, config.sound.rate, baton.clone(), now_ns());
        let shared = Arc::new(Shared {
            layout: Mutex::new(Layout {
                sound: config.sound,
                buffers: config.buffers.clone(),
                microphone: config.microphone.clone(),
                vban_port: config.vban_port.port,
                scenes: config.scenes.iter().cloned().map(Arc::new).collect(),
                controls: config.controls.clone(),
                midi: config.midi.clone(),
                ..Default::default()
            }),
            changed: Condvar::new(),
            status: Mutex::new(Status {
                sources: vec![SlotStatus::default(); SOURCES],
                buses: vec![SlotStatus::default(); BUSES],
                sends: vec![SlotStatus::default(); STRIPS],
                returns: vec![SlotStatus::default(); STRIPS],
                master: None,
                cables: None,
                daws: (0, 0),
            }),
            stop: AtomicBool::new(false),
            conductor: Arc::new(Mutex::new(conductor)),
            baton,
            nudged: AtomicBool::new(false),
            patch: Mutex::new(patch),
            engines: AtomicU64::new(0),
            plugin_states: Mutex::default(),
            plugin_status: Mutex::default(),
            main: Mutex::default(),
            // others may have the same strips
            listeners: Mutex::default(),
            output: Default::default(),
            sendspin: sendspin::Devices::new(controls.clone(), only.is_none()),
            vban: Arc::new(vban::Network::new(only.is_none())),
            controls,
            volumes: Mutex::new([None; BUSES]),
            turns: Mutex::default(),
            recorders: Mutex::new(Recorders::new(config.sound.rate)),
            loudness: Mutex::default(),
            fades: Mutex::default(),
            history: Mutex::default(),
        });
        let (events, heard) = channel();
        let catalog = Catalog::load();
        let manager = Manager::new(shared.clone(), catalog.clone(), heard, events.clone());
        let threads = vec![];
        let mut session = Self {
            shared: shared.clone(),
            events,
            catalog,
            next_key: AtomicU64::new(1),
            threads,
            midi: Default::default(),
        };
        let config = &config.clone().numbered();
        // first all buses, so that everything can be sent to them
        let buses = config.buses.iter().map(|b| session.add_bus(&Bus { to: vec![], ..b.clone() }));
        let buses = buses.collect::<Result<Vec<_>>>()?;
        for (bus, from) in config.buses.iter().zip(buses) {
            if config.main.as_ref() == Some(&bus.id) {
                session.set_main(Some(from))?;
            }
            session.send(from, bus);
        }
        config.inputs.iter().try_for_each(|i| session.add_input(i).map(drop))?;
        // now that all they listen to is there
        let layout = session.layout();
        let of = |id: &String| layout.inputs.iter().find(|i| i.id == *id).map(|i| i.index);
        session.keep_output(config.output.as_ref().and_then(of))?;
        let of = |id: &String| layout.buses.iter().find(|b| b.id == *id).map(|b| b.index);
        session.set_volume_buttons(config.volume_buttons.as_ref().and_then(of))?;
        for (place, input) in layout.inputs.iter().zip(&config.inputs) {
            session.listen(Strip::Input(place.index), &input.ducking);
        }
        for (place, bus) in layout.buses.iter().zip(&config.buses) {
            session.listen(Strip::Bus(place.index), &Ducking { acts_on: None, ..bus.ducking.clone() });
        }
        let nudged = Arc::downgrade(&shared);
        platform::watch(Box::new(move || {
            let Some(shared) = nudged.upgrade() else { return false };
            shared.nudge();
            true
        }));
        let volumes = shared.clone();
        let (run, sound) = (shared, config.sound);
        let supervisor = std::thread::Builder::new().name("supervisor".into());
        let supervisor = supervisor.spawn(move || Supervisor::new(run, sound, only).run());
        session.threads.push(supervisor.map_err(|e| e.to_string())?);
        let plugins = std::thread::Builder::new().name("plugins".into()).spawn(move || manager.run());
        session.threads.push(plugins.map_err(|e| e.to_string())?);
        let volumes = std::thread::Builder::new().name("device volumes".into()).spawn(move || volume::run(&volumes));
        session.threads.push(volumes.map_err(|e| e.to_string())?);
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

    /// How far up the faders of inputs and buses go. Those above that come down to it.
    pub fn set_faders(&self, faders: Faders) -> Result<()> {
        faders.check()?;
        self.controls().set_most(faders.most);
        Ok(())
    }

    /// Gives a device its own buffer, or the one of all others again. Only that device stops for a moment, unless it's
    /// the main output.
    pub fn set_buffer(&self, device: &str, buffer: Option<u32>) -> Result<()> {
        buffer.map_or(Ok(()), Sound::check_buffer)?;
        if self.layout().buffers.get(device).copied() != buffer {
            self.edit(|l| match buffer {
                Some(buffer) => drop(l.buffers.insert(device.to_owned(), buffer)),
                None => drop(l.buffers.remove(device)),
            });
        }
        Ok(())
    }

    /// Chooses the bus whose device everything follows, or none for the first one that's connected. The sound stops for a
    /// moment. While the chosen one isn't connected, it's the first that is.
    pub fn set_main(&self, bus: Option<usize>) -> Result<()> {
        let layout = self.layout();
        if bus.is_some_and(|b| !layout.bus(b).is_some_and(|b| b.goes.is_physical())) {
            return Err("only a physical bus can be the main output".into());
        }
        if bus != layout.main {
            self.edit(|l| l.main = bus);
        }
        Ok(())
    }

    /// Chooses what applications record that weren't given a bus, while others were (Mac). None for the default input.
    pub fn set_microphone(&self, id: Option<String>) {
        self.edit(|l| l.microphone = id);
    }

    /// Keeps the virtual output of an input as the system's default output, or none. The system gets its last real one
    /// back then.
    pub fn keep_output(&self, input: Option<usize>) -> Result<()> {
        let layout = self.layout();
        let id = match input {
            Some(i) => {
                let place = layout.input(i).filter(|i| i.is_output());
                Some(place.ok_or("only an input that shows as an output can be the system's")?.id.clone())
            }
            None => None,
        };
        if id != layout.output {
            self.edit(|l| l.output = id);
        }
        Ok(())
    }
    /// Chooses the bus that the system's volume buttons control while it's kept at our output, or none for the main one.
    pub fn set_volume_buttons(&self, bus: Option<usize>) -> Result<()> {
        let layout = self.layout();
        if bus.is_some_and(|b| layout.bus(b).is_none()) {
            return Err("the bus is gone".into());
        }
        if bus != layout.volume_buttons {
            self.edit(|l| l.volume_buttons = bus);
        }
        Ok(())
    }
    /// Whether another program changed the system's output so often that it's no longer kept
    pub fn output_is_lost(&self) -> bool {
        self.shared.output.lost.load(Relaxed)
    }

    /// Adds an input with its sources at the end. Buses that aren't there are left out.
    pub fn add_input(&self, input: &Input) -> Result<usize> {
        check_name(&input.name)?;
        config::check_channels(input.channels)?;
        config::check_target(input.loudness_target)?;
        let layout = self.layout();
        let index = free(layout.inputs.iter().map(|i| i.index), INPUTS, "inputs")?;
        let strip = &self.controls().inputs[index];
        strip.reset();
        strip.width.set(input.channels);
        strip.level.set_db(input.gain);
        strip.level.mute.store(input.mute, Relaxed);
        strip.solo.store(input.solo, Relaxed);
        input.noise.apply(&strip.effects.noise);
        input.gate.apply(&strip.effects.gate);
        input.equalizer.apply(&strip.effects.equalizer);
        input.compressor.apply(&strip.effects.compressor);
        input.ducking.apply(&strip.effects.ducking);
        self.listen(Strip::Input(index), &input.ducking);
        input.detour.apply(&strip.detour);
        strip.loudness.set_target(input.loudness_target);
        set_routes(&strip.routes, &input.levels, (&input.grids, &input.mixes), &layout);
        layout.buses.iter().filter(|b| input.to.contains(&b.id)).for_each(|b| strip.route(b.index, true));
        let plugins = self.places(&input.plugins);
        let (id, name, channels) = (input.id.clone(), input.name.clone(), input.channels);
        let detour = DetourPlace::of(&input.detour);
        self.edit(|l| {
            let number = number(input.number, l.input_numbers());
            l.inputs.push(InputPlace { index, id, number, name, channels, sources: vec![], detour, plugins });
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
        self.edit(|l| {
            let gone = l.input(index).map(|i| i.id.clone()).unwrap_or_default();
            l.inputs.retain(|i| i.index != index);
            l.controls.retain(|c| !c.does.is_about(&gone));
        });
        // unused, it must not keep others silent
        self.controls().close_input(index);
        lock(&self.shared.loudness).forget(Strip::Input(index).place());
    }
    /// What a strip's ducking listens to and acts on. Inputs and buses that aren't there are left out.
    fn listen(&self, strip: Strip, ducking: &Ducking) {
        let layout = self.layout();
        let set = |indices: &mut dyn Iterator<Item = usize>| indices.fold(0u64, |all, i| all | 1 << i);
        let inputs =
            layout.inputs.iter().filter(|i| ducking.listens_to.contains(&i.id) && strip != Strip::Input(i.index));
        let to = &strip.effects(self.controls()).ducking;
        to.listens.store(set(&mut inputs.map(|i| i.index)), Relaxed);
        let buses = layout.buses.iter().filter(|b| ducking.acts_on.as_ref().is_some_and(|a| a.contains(&b.id)));
        to.only.store(set(&mut buses.map(|b| b.index)), Relaxed);
        to.everywhere.store(ducking.acts_on.is_none(), Relaxed);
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
            for (from, what) in From::ONCE {
                if source.from == from && input.sources.iter().any(|s| s.from == from) {
                    return Err(format!("{} is {what} already", input.name));
                }
            }
            config::check_chosen(&source.channels, input.channels)?;
            vban::check_delay(source.delay)?;
            level(index);
            self.shared.vban.set_delay(index, source.delay);
            let (from, channels) = (source.from.clone(), source.channels.clone());
            input.sources.push(SourcePlace { index, from, channels, direct: source.direct, delay: source.delay });
            Ok(index)
        })
    }
    /// Which channels of its device a source is, counted from 1. Without any, the usual ones.
    pub fn set_source_channels(&self, source: usize, channels: &[usize]) -> Result<()> {
        self.edit(|l| {
            let input = l.inputs.iter_mut().find(|i| i.sources.iter().any(|s| s.index == source));
            let input = input.ok_or("the source is gone")?;
            config::check_chosen(channels, input.channels)?;
            input.sources.iter_mut().filter(|s| s.index == source).for_each(|s| s.channels = channels.into());
            Ok(())
        })
    }
    /// Which channels of its device a bus goes to, counted from 1. Without any, the usual ones. Its matrix is
    /// as usual again.
    pub fn set_bus_outputs(&self, bus: usize, channels: &[usize]) -> Result<()> {
        self.edit(|l| {
            let bus = l.buses.iter_mut().find(|b| b.index == bus).ok_or("the bus is gone")?;
            config::check_chosen(channels, bus.channels)?;
            bus.outputs = channels.into();
            // the sound goes straight to the new ones: when the supervisor has connected those, it takes the matrix away
            let slot = &lock(&self.shared.status).buses[bus.index];
            let usual: Vec<_> = match channels {
                [] => usual(outside(bus.channels), slot.channels, slot.stereo),
                chosen => chosen.iter().map(|c| c - 1).collect(),
            };
            let matrix = (slot.channels > 0).then(|| Matrix::usual(bus.channels, &usual));
            self.controls().buses[bus.index].outputs.set(matrix);
            Ok(())
        })
    }
    /// How many channels a strip has: 1, 2, 4, 6 or 8. Which of them go where is as usual again.
    pub fn set_channels(&self, strip: Strip, channels: usize) -> Result<()> {
        config::check_channels(channels)?;
        let mut recorders = lock(&self.shared.recorders);
        if let Strip::Bus(index) = strip
            && self.layout().channels(strip) != channels
        {
            // a file can't get more or fewer
            recorders.stop(index);
        }
        self.edit(|l| {
            let controls = self.controls();
            let now = match strip {
                Strip::Input(index) => l.inputs.iter_mut().find(|i| i.index == index).map(|i| &mut i.channels),
                Strip::Bus(index) => l.buses.iter_mut().find(|b| b.index == index).map(|b| &mut b.channels),
            };
            let now = now.ok_or("the strip is gone")?;
            if *now == channels {
                return Ok(());
            }
            *now = channels;
            let (width, routes) = match strip {
                Strip::Input(index) => (&controls.inputs[index].width, &controls.inputs[index].routes),
                Strip::Bus(index) => (&controls.buses[index].width, &controls.buses[index].routes),
            };
            (0..BUSES).for_each(|b| routes.set_usual(b));
            match strip {
                Strip::Input(index) => {
                    let sources = l.inputs.iter_mut().filter(|i| i.index == index).flat_map(|i| &mut i.sources);
                    sources.filter(|s| s.channels.len() > outside(channels)).for_each(|s| s.channels.clear());
                }
                Strip::Bus(index) => {
                    controls.inputs.iter().for_each(|i| i.routes.set_usual(index));
                    controls.buses.iter().for_each(|b| b.routes.set_usual(index));
                    let bus = l.buses.iter_mut().filter(|b| b.index == index && b.outputs.len() > outside(channels));
                    bus.for_each(|b| b.outputs.clear());
                    let recorder = l.buses.iter_mut().filter(|b| b.index == index).find_map(|b| b.recorder.as_mut());
                    recorder.into_iter().for_each(|r| r.fit(channels));
                    controls.buses[index].outputs.set(None);
                    controls.buses[index].outputs.set_adaptive(false);
                    // the first two are always left and right, but others are for other speakers now
                    let others = if channels == 1 { 0 } else { 2 };
                    controls.buses[index].lag.channels[others..].iter().for_each(|c| c.reset());
                }
            }
            width.set(channels);
            Ok(())
        })
    }
    /// How a strip's channels become more or fewer on the way to a bus. Levels for other numbers aren't kept.
    pub fn set_mix(&self, strip: Strip, bus: usize, mix: Mix) -> Result<()> {
        self.edit(|l| {
            if !mix.fits(l.channels(strip), l.channels(Strip::Bus(bus))) {
                return Err("these don't have the channels for that".into());
            }
            strip.routes(self.controls()).set_mix(bus, mix);
            Ok(())
        })
    }
    /// The same for the device of a bus
    pub fn set_adaptive(&self, bus: usize, on: bool) {
        self.edit(|_| self.controls().buses[bus].outputs.set_adaptive(on));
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
        config::check_channels(bus.channels)?;
        config::check_chosen(&bus.outputs, bus.channels)?;
        config::check_matrix(bus)?;
        config::check_recorder(bus)?;
        bus.vban.check()?;
        bus.delay.check(bus.channels)?;
        config::check_target(bus.loudness_target)?;
        let index = free(self.layout().buses.iter().map(|b| b.index), BUSES, "buses")?;
        self.controls().open_bus(index);
        self.controls().buses[index].width.set(bus.channels);
        self.controls().buses[index].outputs.set(bus.matrix.as_deref().map(config::matrix));
        self.controls().buses[index].outputs.set_adaptive(bus.adaptive);
        let effects = &self.controls().buses[index].effects;
        effects.reset();
        bus.equalizer.apply(&effects.equalizer);
        bus.compressor.apply(&effects.compressor);
        bus.noise.apply(&effects.noise);
        bus.ducking.apply(&effects.ducking);
        self.listen(Strip::Bus(index), &Ducking { acts_on: None, ..bus.ducking.clone() });
        bus.limiter.apply(&effects.limiter);
        bus.detour.apply(&self.controls().buses[index].detour);
        bus.delay.apply(&self.controls().buses[index].lag);
        self.controls().buses[index].loudness.set_target(bus.loudness_target);
        let level = &self.controls().buses[index].level;
        level.set_db(bus.gain);
        level.mute.store(bus.mute, Relaxed);
        let goes = Goes::of(bus);
        let (id, name, plugins) = (bus.id.clone(), bus.name.clone(), self.places(&bus.plugins));
        let (channels, outputs, detour) = (bus.channels, bus.outputs.clone(), DetourPlace::of(&bus.detour));
        self.edit(|l| {
            let number = number(bus.number, l.bus_numbers(goes.is_physical()));
            let (recorder, heard_by) = (bus.recorder.clone(), bus.heard_by.clone());
            let (sendspin, vban, device_volume) = (bus.sendspin, bus.vban.clone(), bus.device_volume);
            l.buses.push(BusPlace {
                index,
                id,
                number,
                name,
                channels,
                goes,
                heard_by,
                recorder,
                outputs,
                sendspin,
                vban,
                device_volume,
                detour,
                plugins,
            });
        });
        self.send(index, bus);
        Ok(index)
    }
    fn send(&self, from: usize, bus: &Bus) {
        let layout = self.layout();
        set_routes(&self.controls().buses[from].routes, &bus.levels, (&bus.grids, &bus.mixes), &layout);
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
        let plain = goes == Goes::Virtual { microphone: false, daw: false };
        let mut recorders = lock(&self.shared.recorders);
        if !plain {
            recorders.forget(index, &self.shared.patch);
        }
        self.edit(|l| {
            // of the other kind, it needs one of those
            let other = number(0, l.bus_numbers(goes.is_physical()));
            for bus in l.buses.iter_mut().filter(|b| b.index == index) {
                if bus.goes.is_physical() != goes.is_physical() {
                    bus.number = other;
                }
                bus.device_volume &= goes.is_physical();
                if goes.is_physical() {
                    bus.heard_by.clear();
                }
                bus.recorder = bus.recorder.take().filter(|_| plain);
                if bus.goes != goes {
                    // another device has other channels
                    bus.outputs.clear();
                    self.controls().buses[index].outputs.set(None);
                    self.controls().buses[index].outputs.set_adaptive(false);
                }
                bus.goes = goes.clone();
            }
        });
    }
    /// Whether a bus's fader can be the volume of its device, or why not
    pub fn check_device_volume(&self, bus: usize) -> Result<()> {
        self.shared.dial(&self.shared.device_of(bus).ok_or("Not open")?).map(drop)
    }
    /// Makes a bus's fader the volume of its device too, or not any more. Either way it stays as loud as it is. Only one
    /// bus has the volume of a device.
    pub fn set_device_volume(&self, bus: usize, on: bool) -> Result<()> {
        if self.layout().bus(bus).is_none_or(|b| b.device_volume == on) {
            return Ok(());
        }
        let level = |b: usize| &self.controls().buses[b].level;
        let mut others = vec![];
        if on {
            let id = self.shared.device_of(bus).ok_or("Not open")?;
            others.extend((0..BUSES).filter(|b| *b != bus && self.shared.device_of(*b).as_ref() == Some(&id)));
            volume::join(&self.shared.dial(&id)?, level(bus)).ok_or("Not open")?;
        } else {
            volume::part(level(bus));
        }
        self.edit(|l| {
            for b in &mut l.buses {
                if others.contains(&b.index) && std::mem::take(&mut b.device_volume) {
                    volume::part(level(b.index));
                }
                if b.index == bus {
                    b.device_volume = on;
                }
            }
        });
        Ok(())
    }
    /// The volume of a bus's device in percent, if its fader is that
    pub fn device_volume(&self, bus: usize) -> Option<u32> {
        lock(&self.shared.volumes)[bus]
    }
    /// What a recorder writes, and where. Not while it does.
    pub fn set_recorder(&self, bus: usize, recorder: Recorder) -> Result<()> {
        let recorders = lock(&self.shared.recorders);
        if recorders.status(bus).recording {
            return Err("It's recording".into());
        }
        self.edit(|l| {
            let bus = l.buses.iter_mut().find(|b| b.index == bus).ok_or("the bus is gone")?;
            recorder.format().check(bus.channels)?;
            *bus.recorder.as_mut().ok_or("It isn't a recorder")? = recorder;
            Ok(())
        })
    }
    /// Starts a new file, or ends the one there is. Why one couldn't start is in [`Session::recorder`] too.
    pub fn record(&self, bus: usize, on: bool) -> Result<()> {
        let mut recorders = lock(&self.shared.recorders);
        if !on {
            recorders.stop(bus);
            return Ok(());
        }
        let layout = self.layout();
        recorders.start(layout.bus(bus).ok_or("the bus is gone")?, &self.shared.patch)
    }
    /// What a recorder does, or did last
    pub fn recorder(&self, bus: usize) -> RecorderStatus {
        lock(&self.shared.recorders).status(bus)
    }
    /// Ends all files, and waits until they're whole.
    pub fn end_recordings(&self) {
        lock(&self.shared.recorders).end();
    }
    /// Lets an application record a virtual bus instead of its microphone, or gives that back. It records one at a time.
    pub fn set_heard_by(&self, bus: usize, app: &str, on: bool) -> Result<()> {
        let layout = self.layout();
        let place = layout.bus(bus).ok_or("the bus is gone")?;
        if on && (place.goes.is_physical() || place.recorder.is_some()) {
            return Err("only virtual buses can be recorded by applications".into());
        }
        self.edit(|l| {
            l.buses.iter_mut().filter(|b| on || b.index == bus).for_each(|b| {
                b.heard_by.retain(|a| !a.eq_ignore_ascii_case(app));
            });
            l.buses.iter_mut().filter(|b| on && b.index == bus).for_each(|b| b.heard_by.push(app.into()));
        });
        Ok(())
    }
    /// The applications that record now. It's only looked at while a bus is for some.
    pub fn listeners(&self) -> Vec<Listener> {
        lock(&self.shared.listeners).clone()
    }
    /// Offers a bus to Sendspin servers, or not any more: then they're forgotten.
    pub fn set_sendspin(&self, bus: usize, on: bool) {
        self.edit(|l| l.buses.iter_mut().filter(|b| b.index == bus).for_each(|b| b.sendspin = on));
    }
    /// How a strip is doing as a Sendspin device, by its ID
    pub fn sendspin(&self, strip: &str) -> busmix_sendspin::Status {
        self.shared.sendspin.status(strip)
    }
    /// Makes the last code useless for pairing.
    pub fn new_sendspin_code(&self, strip: &str) {
        self.shared.sendspin.new_code(strip);
    }
    pub fn forget_sendspin(&self, strip: &str, server: &str) {
        self.shared.sendspin.forget(strip, server);
    }
    /// Sets where a bus is sent with VBAN.
    pub fn set_vban(&self, bus: usize, sent: vban::Sent) -> Result<()> {
        sent.check()?;
        self.edit(|l| l.buses.iter_mut().filter(|b| b.index == bus).for_each(|b| b.vban = sent.clone()));
        Ok(())
    }
    /// Why a bus with this ID can't be sent, as far as this computer knows
    pub fn vban_problem(&self, bus: &str) -> Option<String> {
        self.shared.vban.sending_problem(bus)
    }
    /// Sets where VBAN streams come in, for all inputs.
    pub fn set_vban_port(&self, port: u16) -> Result<()> {
        vban::check_port(port)?;
        if port != self.layout().vban_port {
            self.edit(|l| l.vban_port = port);
        }
        Ok(())
    }
    /// Listens for streams though no input has one, so that [`Session::vban`] shows them.
    pub fn watch_vban(&self, watch: bool) {
        self.shared.vban.watched.store(watch, Relaxed);
    }
    pub fn vban(&self) -> vban::Vban {
        self.shared.vban.status()
    }
    /// How a source is doing that's a VBAN stream
    pub fn vban_source(&self, source: usize) -> Option<vban::VbanSource> {
        let layout = lock(&self.shared.layout);
        let place = layout.inputs.iter().flat_map(|i| &i.sources).find(|s| s.index == source)?;
        if let From::Vban(stream) = &place.from { Some(self.shared.vban.source(source, stream)) } else { None }
    }
    /// How long after it was sent a VBAN stream is played, in milliseconds
    pub fn set_delay(&self, source: usize, delay: u32) -> Result<()> {
        vban::check_delay(delay)?;
        self.shared.vban.set_delay(source, delay);
        // nothing has to be connected again
        let mut layout = lock(&self.shared.layout);
        let all = layout.inputs.iter_mut().flat_map(|i| &mut i.sources);
        all.filter(|s| s.index == source).for_each(|s| s.delay = delay);
        Ok(())
    }
    pub fn remove_bus(&self, index: usize) {
        let mut recorders = lock(&self.shared.recorders);
        recorders.forget(index, &self.shared.patch);
        self.edit(|l| {
            let gone = l.bus(index).map(|b| b.id.clone()).unwrap_or_default();
            l.buses.retain(|b| b.index != index);
            l.controls.retain(|c| !c.does.is_about(&gone));
            l.main = l.main.filter(|m| *m != index);
            l.volume_buttons = l.volume_buttons.filter(|b| *b != index);
        });
        self.controls().close_bus(index);
        lock(&self.shared.loudness).forget(Strip::Bus(index).place());
    }

    /// Whether a bus plays later, by what its [`busmix_engine::Lag`] says.
    pub fn set_delayed(&self, bus: usize, on: bool) {
        // the engine gets what it needs for that right away
        self.edit(|_| self.controls().buses[bus].lag.on.store(on, Relaxed));
    }

    /// Measures how loud a strip's whole programme is, until it's stopped.
    pub fn measure(&self, strip: Strip, what: Measure) {
        if self.layout().has(strip) {
            lock(&self.shared.loudness).measure(strip.place(), strip.loudness(self.controls()), what);
        }
    }
    /// Keeps the momentary and short-term loudness going for a moment, for who looks at it.
    pub fn watch_loudness(&self, strip: Strip) {
        if self.layout().has(strip) {
            lock(&self.shared.loudness).watch(strip.place(), strip.loudness(self.controls()));
        }
    }
    pub fn loudness(&self, strip: Strip) -> Measured {
        lock(&self.shared.loudness).measured(strip.place(), strip.loudness(self.controls()))
    }
    pub fn is_measured(&self, strip: Strip) -> bool {
        lock(&self.shared.loudness).is_on(strip.place())
    }
    /// The momentary and short-term loudness of the last five minutes, each half second, oldest first
    pub fn loudness_course(&self, strip: Strip) -> Vec<[f32; 2]> {
        lock(&self.shared.loudness).course(strip.place())
    }

    /// Connects a strip's insert to something else.
    pub fn set_detour(&self, strip: Strip, detour: DetourPlace) -> Result<()> {
        config::check_chosen(&detour.outputs, 2).and_then(|()| config::check_chosen(&detour.inputs, 2))?;
        self.edit(|l| {
            if l.channels(strip) > 2 && !detour.is_empty() {
                return Err("an insert needs a strip with 2 channels".into());
            }
            let place = match strip {
                Strip::Input(index) => l.inputs.iter_mut().find(|i| i.index == index).map(|i| &mut i.detour),
                Strip::Bus(index) => l.buses.iter_mut().find(|b| b.index == index).map(|b| &mut b.detour),
            };
            let place = place.ok_or("the strip is gone")?;
            strip.detour(self.controls()).set_returns(detour.returns());
            *place = detour;
            Ok(())
        })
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
            if l.channels(strip) > 2 {
                return Err("plugins need a strip with 2 channels".into());
            }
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
    /// Moves an input or a bus to another place among those of its kind: inputs, physical or virtual buses. That's only
    /// how they're shown, so the main output stays what it is.
    pub fn move_strip(&self, strip: Strip, to: usize) {
        fn place<T>(all: &mut Vec<T>, from: usize, to: usize, alike: impl Fn(&T) -> bool) {
            let places: Vec<usize> = (0..all.len()).filter(|i| alike(&all[*i])).collect();
            let to = places[to.min(places.len() - 1)];
            let moved = all.remove(from);
            all.insert(to, moved);
        }
        let master = lock(&self.shared.status).master;
        self.edit(|l| match strip {
            Strip::Input(index) => {
                if let Some(from) = l.inputs.iter().position(|i| i.index == index) {
                    place(&mut l.inputs, from, to, |_| true);
                }
            }
            Strip::Bus(index) => {
                let Some(from) = l.buses.iter().position(|b| b.index == index) else { return };
                let physical = l.buses[from].goes.is_physical();
                let first = |l: &Layout| l.buses.iter().find(|b| b.goes.is_physical()).map(|b| b.index);
                let before = first(l);
                place(&mut l.buses, from, to, |b| b.goes.is_physical() == physical);
                // without a choice, it would be the first one from the next start on
                if l.main.is_none() && first(l) != before {
                    l.main = master.filter(|m| l.bus(*m).is_some_and(|b| b.goes.is_physical()));
                }
            }
        });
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
        // the same way out and back would mix both
        bus.detour = Detour::default();
        // the device's volume is the first one's, and two streams with one name are taken for one
        bus.device_volume = false;
        // applications record only one
        bus.heard_by.clear();
        bus.vban = vban::Sent::default();
        let copy = self.add_bus(&bus)?;
        let controls = self.controls();
        let inputs = layout.inputs.iter().map(|i| &controls.inputs[i.index].routes);
        let routes = inputs.chain(layout.buses.iter().map(|b| &controls.buses[b.index].routes));
        routes.for_each(|r| {
            r.set_db(copy, r.db(index));
            r.set_mix(copy, r.mix(index));
            r.set_centre(copy, r.centre(index));
            r.set_grid(copy, r.grid(index));
        });
        layout.inputs.iter().filter(|i| controls.inputs[i.index].routed(index)).for_each(|i| {
            controls.inputs[i.index].route(copy, true);
        });
        layout.inputs.iter().map(|i| &controls.inputs[i.index].effects.ducking.only).for_each(|only| {
            if only.load(Relaxed) & 1 << index != 0 {
                only.fetch_or(1 << copy, Relaxed);
            }
        });
        layout.buses.iter().filter(|b| controls.buses[b.index].routed(index)).for_each(|b| {
            controls.send_bus(b.index, copy, true);
        });
        Ok(copy)
    }
    /// Adds a copy of an input. Other programs don't see that one, as the first keeps its place there.
    pub fn duplicate_input(&self, index: usize) -> Result<usize> {
        let layout = self.layout();
        let at = layout.inputs.iter().position(|i| i.index == index).ok_or("the input is gone")?;
        let mut input = self.config().inputs.swap_remove(at);
        input.id = new_id();
        input.name = layout.free_name(&input.name);
        input.detour = Detour::default();
        input.sources.retain(|s| !matches!(s.from, From::Output | From::Daw | From::Sendspin));
        self.add_input(&input)
    }

    /// The setup as it is now, for saving. Levels on their way in a scene are where they go.
    pub fn config(&self) -> Config {
        let (controls, layout) = (self.controls(), self.layout());
        // what a fader shows; exact values would never look tidy
        let round = |db: f32| (db * 10.0).round() / 10.0;
        let level = |strip: Strip, db: f32| round(self.shared.going(strip).unwrap_or(db));
        let to = |routed: &dyn Fn(usize) -> bool| {
            layout.buses.iter().filter(|b| routed(b.index)).map(|b| b.id.clone()).collect()
        };
        let levels = |routes: &Routes| {
            let levels = layout.buses.iter().map(|b| (b.id.clone(), round(routes.db(b.index))));
            levels.filter(|(_, db)| *db != 0.0).collect()
        };
        let grids = |routes: &Routes| {
            let grids =
                layout.buses.iter().filter_map(|b| Some((b.id.clone(), config::crossings(&routes.grid(b.index)?))));
            grids.collect()
        };
        let mixes = |routes: &Routes| {
            let mixes = layout.buses.iter().filter_map(|b| Some((b.id.clone(), Conversion::of(routes, b.index)?)));
            mixes.collect()
        };
        let ducking = |ducking: &busmix_engine::Ducking| {
            let (listens, only) = (ducking.listens.load(Relaxed), ducking.only.load(Relaxed));
            let inputs = layout.inputs.iter().filter(|i| listens & 1 << i.index != 0);
            let everywhere = ducking.everywhere.load(Relaxed);
            Ducking {
                listens_to: inputs.map(|i| i.id.clone()).collect(),
                acts_on: (!everywhere).then(|| to(&|b| only & 1 << b != 0)),
                ..Ducking::of(ducking)
            }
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
        let detour = |controls: &busmix_engine::Detour, place: &DetourPlace| {
            let DetourPlace { daw, output, outputs, input, inputs } = place.clone();
            let (on, silent) = (controls.on.load(Relaxed), controls.silent.load(Relaxed));
            let (send, back) = (round(controls.send.db()), round(controls.back.db()));
            Detour { on, daw, output, outputs, input, inputs, send, back, silent }
        };
        let source = |s: &SourcePlace| {
            let level = &controls.sources[s.index];
            let (gain, mute) = (round(level.db()), level.mute.load(Relaxed));
            Source { from: s.from.clone(), channels: s.channels.clone(), direct: s.direct, delay: s.delay, gain, mute }
        };
        let input = |i: &InputPlace| {
            let strip = &controls.inputs[i.index];
            Input {
                id: i.id.clone(),
                number: i.number,
                name: i.name.clone(),
                channels: i.channels,
                gain: level(Strip::Input(i.index), strip.level.db()),
                mute: strip.level.mute.load(Relaxed),
                solo: strip.solo.load(Relaxed),
                to: to(&|b| strip.routed(b)),
                levels: levels(&strip.routes),
                grids: grids(&strip.routes),
                mixes: mixes(&strip.routes),
                noise: NoiseRemoval::of(&strip.effects.noise),
                gate: Gate::of(&strip.effects.gate),
                equalizer: Equalizer::of(&strip.effects.equalizer),
                compressor: Compressor::of(&strip.effects.compressor),
                ducking: ducking(&strip.effects.ducking),
                detour: detour(&strip.detour, &i.detour),
                plugins: i.plugins.iter().map(plugin).collect(),
                loudness_target: strip.loudness.target(),
                sources: i.sources.iter().map(source).collect(),
            }
        };
        let bus = |b: &BusPlace| {
            let bus = &controls.buses[b.index];
            let (device, microphone, daw) = match &b.goes {
                Goes::Device(device) => (Some(device.clone()), false, false),
                Goes::Virtual { microphone, daw } => (None, *microphone, *daw),
            };
            let device_matrix = bus.outputs.get().filter(|_| b.goes.is_physical());
            Bus {
                id: b.id.clone(),
                number: b.number,
                name: b.name.clone(),
                channels: b.channels,
                device,
                outputs: b.outputs.clone(),
                matrix: device_matrix.map(|m| config::matrix_crossings(&m)),
                adaptive: bus.outputs.adaptive() && b.goes.is_physical(),
                microphone,
                daw,
                heard_by: b.heard_by.clone(),
                recorder: b.recorder.clone(),
                sendspin: b.sendspin,
                vban: b.vban.clone(),
                device_volume: b.device_volume,
                gain: level(Strip::Bus(b.index), bus.level.db()),
                mute: bus.level.mute.load(Relaxed),
                to: to(&|t| bus.routed(t)),
                levels: levels(&bus.routes),
                grids: grids(&bus.routes),
                mixes: mixes(&bus.routes),
                noise: NoiseRemoval::of(&bus.effects.noise),
                equalizer: Equalizer::of(&bus.effects.equalizer),
                compressor: Compressor::of(&bus.effects.compressor),
                ducking: ducking(&bus.effects.ducking),
                limiter: Limiter::of(&bus.effects.limiter),
                detour: detour(&bus.detour, &b.detour),
                plugins: b.plugins.iter().map(plugin).collect(),
                delay: config::Delay::of(&bus.lag),
                loudness_target: bus.loudness.target(),
            }
        };
        Config {
            sound: layout.sound,
            buffers: layout.buffers.clone(),
            main: layout.main.and_then(|b| layout.bus(b)).map(|b| b.id.clone()),
            microphone: layout.microphone.clone(),
            output: layout.kept_output().map(|i| i.id.clone()),
            volume_buttons: layout.volume_buttons.and_then(|b| layout.bus(b)).map(|b| b.id.clone()),
            inputs: layout.inputs.iter().map(input).collect(),
            buses: layout.buses.iter().map(bus).collect(),
            vban_port: config::VbanPort { port: layout.vban_port },
            faders: Faders { most: controls.most() },
            scenes: layout.scenes.iter().map(|s| Scene::clone(s)).collect(),
            controls: layout.controls.clone(),
            midi: layout.midi.clone(),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.end_recordings();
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
    fn start(shared: Arc<Shared>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let run = move || {
            platform::audio_thread(4_000_000);
            while !stopped.load(Relaxed) {
                let next = lock(&shared.conductor).stand_in(now_ns());
                let wait = Duration::from_nanos(next.saturating_sub(now_ns()));
                platform::sleep(wait.clamp(Duration::from_micros(50), Duration::from_millis(20)));
            }
        };
        // without it, sound goes on only while no main output leaves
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

/// What is opened, once for all that use it.
#[derive(Clone, Debug, PartialEq)]
enum Plug {
    /// A device, by its ID
    Input(String),
    Output(String),
    App {
        id: String,
        direct: bool,
    },
    Tone(f32),
    /// The mixer's side of a virtual device, by its ID and with its channels. And whether it has to be another one as it
    /// has a volume, which is so on Windows.
    Apps(String, usize, bool),
    Microphone(String, usize),
    /// A strip that Sendspin servers use, by its ID
    Sendspin(String, Role),
    /// A stream for the source with this place, which has a delay of its own
    Arriving(vban::Stream, usize),
    /// A bus that's sent, by its ID and with its channels
    Sent(String, usize),
}

impl Plug {
    fn plays(&self) -> bool {
        matches!(self, Plug::Output(_) | Plug::Microphone(..) | Plug::Sendspin(_, Role::Source) | Plug::Sent(..))
    }
    fn is_ours(&self) -> bool {
        matches!(self, Plug::Apps(..) | Plug::Microphone(..))
    }
    /// The ID of a device that isn't the mixer's
    fn device(&self) -> Option<&String> {
        if let Plug::Input(id) | Plug::Output(id) = self { Some(id) } else { None }
    }
}

struct Line {
    plug: Plug,
    name: String,
    /// The left and right side's channels, counted from 0
    stereo: [usize; 2],
    stream: Option<Stream>,
    /// What that was opened with
    sound: Sound,
    link: Option<LinkStats>,
    problem: Option<String>,
    retry: Option<Instant>,
    /// Which opening of all there were
    opening: u64,
    /// It has the clock's own blocks, without anything between
    direct: bool,
    /// For an output: how long sound takes through it if it's the clock, in nanoseconds
    before: f64,
    part: Part,
}

/// What a line is for. Inputs can be opened a second time before the first one is closed.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    InUse,
    /// It will take another line's place
    Spare(usize, Instant),
    /// Another one took its place, and it's closed then
    Leaving(Instant),
}

impl Line {
    fn new(plug: Plug, stereo: [usize; 2]) -> Self {
        Self {
            plug,
            name: String::new(),
            stereo,
            stream: None,
            sound: Sound::default(),
            link: None,
            problem: None,
            retry: None,
            opening: 0,
            direct: false,
            before: 0.0,
            part: Part::InUse,
        }
    }
    fn glitches(&self) -> u64 {
        let lost = self.stream.as_ref().map_or(0, |s| s.activity.lost.load(Relaxed));
        lost + self.link.as_ref().map_or(0, |l| l.underruns() + l.resyncs())
    }
}

/// A source or a bus
#[derive(Default)]
struct Slot {
    want: Option<Want>,
    name: String,
    /// The line it's on, if there is something to connect it to
    line: Option<usize>,
    /// Why not
    problem: Option<String>,
    /// What the engine was told: the line, the strip and the channels
    patched: Option<(usize, usize, Tap)>,
    using: Vec<usize>,
    /// The opening it has seen, and the glitches there were then
    seen: Option<(u64, u64)>,
    opened: u64,
    /// Those of earlier openings
    glitches: u64,
}

struct Supervisor {
    shared: Arc<Shared>,
    timer: Option<Timer>,
    /// The engine's rate, and the buffer of all that have no other
    sound: Sound,
    buffers: BTreeMap<String, u32>,
    /// The bus that was chosen as the main output
    main: Option<usize>,
    /// Sources, then buses
    slots: Vec<Slot>,
    /// Feeds of the engine, then its outputs
    lines: Vec<Option<Line>>,
    /// The line whose device is the clock
    master: Option<usize>,
    /// The one that will be, and since when
    heir: Option<(usize, Instant)>,
    only: Option<Only>,
    /// The layout's version that `slots` follow
    version: u64,
    /// When to set the virtual devices again, unless that worked
    cables: Option<Instant>,
    cable_problem: Option<String>,
    /// The applications that play to those
    router: platform::Router,
    /// Keeps the system at our output
    keeper: Option<output::Keeper>,
    shared_apps: Vec<Routed>,
    /// When to look again who records
    listened: Option<Instant>,
    openings: u64,
    /// The default input and output last seen that weren't our own
    defaults: [Option<String>; 2],
    /// Where music programs find the mixer, or why they can't
    daw: std::result::Result<Server, String>,
    daw_problem: Option<String>,
    /// The engine has both ends of it
    daw_joined: bool,
    /// The ways that have a converter, and when that was last wanted
    converters: HashMap<(usize, Option<usize>), Instant>,
    /// The same for the buses that play later
    lags: HashMap<usize, Instant>,
}

/// Which channels a strip uses of a device with so many, counted from 0.
fn using(want: &Want, channels: usize, stereo: [usize; 2]) -> Vec<usize> {
    if !want.channels.is_empty() {
        return want.channels.iter().map(|c| c - 1).collect();
    }
    usual(want.width, channels, stereo)
}

/// Those of a strip with so many if none were chosen.
fn usual(width: usize, channels: usize, stereo: [usize; 2]) -> Vec<usize> {
    if width == 2 && channels > 1 && stereo.iter().all(|c| *c < channels) {
        return stereo.to_vec();
    }
    (0..channels.min(width)).collect()
}

fn resolve<'a>(devices: &'a [Device], wanted: &str, input: bool) -> Result<&'a Device> {
    let usable = |d: &&Device| d.problem.is_some() || if input { d.inputs > 0 } else { d.outputs > 0 };
    let found = if wanted == "default" {
        devices.iter().filter(usable).find(|d| if input { d.default_input } else { d.default_output })
    } else {
        let mut all = devices.iter().filter(usable);
        all.clone().find(|d| d.id == wanted).or_else(|| all.find(|d| d.name == wanted))
    };
    let device = found.ok_or("not connected")?;
    if let Some(problem) = &device.problem {
        return Err(problem.clone());
    }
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
fn label(what: &What, devices: &[Device]) -> String {
    let device = |d: &str, input| resolve(devices, d, input).map_or_else(|_| d.to_owned(), |d| d.name.clone());
    match what {
        What::Source(from, _) => match from {
            From::Device(d) if d == "default" => "Default input".into(),
            From::Device(d) => device(d, true),
            From::App(app) => platform::app_name(app),
            From::Tone(hz) => format!("{hz} Hz tone"),
            From::Vban(stream) => stream.name.clone(),
            From::Output | From::Daw | From::Sendspin => String::new(),
        },
        What::Apps(_) => "Output in apps".into(),
        What::Shared(app, _) => platform::app_name(app),
        What::Output(d) if d == "default" => "Default output".into(),
        What::Output(d) => device(d, false),
        What::Microphone(_) => "Microphone in apps".into(),
        What::Daw => "Output in DAWs".into(),
        What::Sendspin(..) => "Sendspin".into(),
        What::Vban(_) => "VBAN".into(),
    }
}

/// What has to be opened for a slot, what to call it, and its channels for the left and right side.
fn plug(slot: usize, want: &Want, devices: &[Device], kept: Option<&str>) -> Result<(Plug, String, [usize; 2])> {
    let plug = match &want.what {
        What::Source(From::Device(d), _) => {
            let d = resolve(devices, d, true)?;
            return Ok((Plug::Input(d.id.clone()), d.name.clone(), d.stereo_inputs));
        }
        What::Output(d) => {
            let d = resolve(devices, d, false)?;
            return Ok((Plug::Output(d.id.clone()), d.name.clone(), d.stereo_outputs));
        }
        What::Source(From::App(app), direct) => Plug::App { id: app.clone(), direct: *direct },
        What::Source(From::Tone(hz), _) => Plug::Tone(*hz),
        What::Source(From::Vban(stream), _) => Plug::Arriving(stream.clone(), slot),
        What::Source(From::Output | From::Daw | From::Sendspin, _) | What::Daw => return Err("it has no device".into()),
        What::Apps(id) | What::Shared(_, id) => Plug::Apps(id.clone(), want.width, cfg!(windows) && kept == Some(id)),
        What::Microphone(id) => Plug::Microphone(id.clone(), want.width),
        What::Sendspin(id, role) => Plug::Sendspin(id.clone(), *role),
        What::Vban(id) => Plug::Sent(id.clone(), want.width),
    };
    Ok((plug, label(&want.what, devices), [0, 1]))
}

/// Why nothing comes back from a music program
const UNPLAYED: &str = "no program plays to it";

/// Tells the engine what a slot is connected to: its feed or output, the strip, and the channels.
fn connect(
    patch: &mut Patch,
    slot: usize,
    to: Option<(usize, usize, Tap)>,
) -> std::result::Result<(), busmix_engine::PatchError> {
    let end = to.map(|(line, _, tap)| (line, tap));
    match slot {
        RETURNS.. => patch.detour_back(slot - RETURNS, end),
        SENDS.. => patch.detour_out(slot - SENDS, end),
        SOURCES.. => patch.bus(slot - SOURCES, end),
        _ => patch.source(slot, to.map(|(feed, input, tap)| (input, feed, tap))),
    }
}

impl Supervisor {
    fn new(shared: Arc<Shared>, sound: Sound, only: Option<Only>) -> Self {
        let controls = shared.controls.clone();
        let daw = match only {
            Some(_) => platform::daw_memory().map(|memory| Server::new(Arc::new(memory))),
            None => Err("not without the virtual devices".into()),
        };
        Self {
            timer: Some(Timer::start(shared.clone())),
            shared,
            sound,
            buffers: BTreeMap::new(),
            main: None,
            slots: (0..SLOTS).map(|_| Slot::default()).collect(),
            lines: (0..FEEDS + OUTPUTS).map(|_| None).collect(),
            master: None,
            heir: None,
            only,
            version: u64::MAX,
            cables: None,
            cable_problem: None,
            router: platform::Router::new(controls),
            keeper: None,
            shared_apps: vec![],
            listened: None,
            openings: 0,
            defaults: load_defaults(),
            daw,
            daw_problem: None,
            daw_joined: false,
            converters: HashMap::new(),
            lags: HashMap::new(),
        }
    }

    fn run(mut self) {
        while !self.shared.stop.load(SeqCst) {
            self.step();
            let layout = lock(&self.shared.layout);
            let shared = &self.shared;
            let same =
                |l: &mut Layout| l.version == self.version && !shared.stop.load(SeqCst) && !shared.nudged.load(SeqCst);
            drop(shared.changed.wait_timeout_while(layout, self.patience(), same));
            if self.shared.nudged.swap(false, SeqCst) {
                // what didn't work may do now
                self.lines.iter_mut().flatten().for_each(|l| l.retry = None);
            }
        }
        self.shared.sendspin.close();
        // applications leave before their devices do
        self.keep(None);
        self.router.set(vec![], vec![], None, &[], self.sound.rate, vec![]);
        (0..self.lines.len()).for_each(|i| self.close(i));
    }

    /// Creates, renames and removes our virtual devices.
    fn set_cables(&mut self, layout: &Layout) {
        if self.only.is_none() {
            return;
        }
        let result = platform::set_cables(&layout.cables(&self.shared_apps), self.sound.rate);
        self.cables = (result != Ok(true)).then(|| Instant::now() + CHECK);
        self.cable_problem = result.err();
    }

    /// Keeps the system at the output of this input, or no longer.
    fn keep(&mut self, input: Option<&InputPlace>) {
        let id = input.filter(|_| self.only.is_some()).map(|i| &i.id);
        if self.keeper.as_ref().map(|k| &k.id) == id {
            return;
        }
        // the system goes back first
        if self.keeper.take().is_some() {
            platform::end_volumes();
        }
        self.keeper =
            id.and_then(|id| output::Keeper::start(self.shared.clone(), id.clone(), self.defaults[1].clone()));
    }

    /// Notes which applications record, if that matters to a bus.
    fn listen(&mut self, layout: &Layout) {
        let mut cables: Vec<_> = layout.hearing().into_iter().map(|h| h.cable).collect();
        cables.dedup();
        if cables.is_empty() {
            lock(&self.shared.listeners).clear();
            self.listened = None;
        } else if self.listened.is_none_or(|t| Instant::now() >= t) {
            let now = platform::listeners(&layout.hearing(), &cables);
            *lock(&self.shared.listeners) = now;
            self.listened = Some(Instant::now() + CHECK);
        }
    }

    /// Tells music programs which channels there are, and joins them to the engine.
    fn set_daws(&mut self, layout: &Layout) {
        self.daw_problem = None;
        let [outputs, inputs] = layout.daw_names();
        let server = match &self.daw {
            Ok(server) => server,
            Err(e) => {
                self.daw_problem = Some(e.clone());
                return;
            }
        };
        if let Err(e) = server.set(self.sound.rate, &outputs, &inputs) {
            self.daw_problem = Some(e);
            return;
        }
        server.tidy();
        let used = !outputs.is_empty() || !inputs.is_empty();
        if used == self.daw_joined {
            return;
        }
        let mut patch = lock(&self.shared.patch);
        let (feed, output) = (busmix_engine::FEEDS - 1, busmix_engine::OUTPUTS - 1);
        // the engine takes nothing while it doesn't run: then it's told later
        let done = if used {
            let (supply, drain) = server.ends();
            patch.supply(feed, supply).and_then(|()| patch.drain(output, drain))
        } else {
            patch.feed(feed, None).and_then(|()| patch.output(output, None))
        };
        if done.is_ok() {
            self.daw_joined = used;
        }
    }
    /// The engine's blocks are about to be others.
    fn forget_blocks(&self) {
        if let Ok(server) = &self.daw {
            server.forget_blocks();
        }
    }

    /// What something has to be opened with.
    fn sound_of(&self, plug: &Plug) -> Sound {
        let own = plug.device().and_then(|id| self.buffers.get(id));
        Sound { buffer: own.copied().unwrap_or(self.sound.buffer), ..self.sound }
    }

    /// Ends everything that runs with other settings. What follows opens it again.
    fn set_sound(&mut self, sound: Sound, buffers: BTreeMap<String, u32>) {
        let rate = std::mem::replace(&mut self.sound, sound).rate;
        self.buffers = buffers;
        let changed = |s: &Self, i: usize| s.lines[i].as_ref().is_some_and(|l| l.sound != s.sound_of(&l.plug));
        // the engine has the main output's blocks, and links to others never forget the largest there were
        let all = self.master.is_some_and(|m| changed(self, m));
        for i in 0..self.lines.len() {
            if all || changed(self, i) {
                self.close(i);
                self.lines[i].iter_mut().for_each(|l| l.retry = None);
            }
        }
        if sound.rate != rate {
            // files have one rate
            let shared = self.shared.clone();
            let mut recorders = lock(&shared.recorders);
            recorders.end();
            recorders.rate = sound.rate;
            // no audio thread is left that uses the engine
            self.timer = None;
            let (engine, patch) = engine(sound.rate, self.shared.controls.clone());
            let conductor = Conductor::new(engine, sound.rate, self.shared.baton.clone(), now_ns());
            {
                let mut last = lock(&self.shared.patch);
                (*lock(&self.shared.conductor), *last) = (conductor, patch);
                self.shared.engines.fetch_add(1, Release);
            }
            self.slots.iter_mut().for_each(|s| s.patched = None);
            self.daw_joined = false;
            self.converters.clear();
            self.lags.clear();
            self.timer = Some(Timer::start(self.shared.clone()));
            self.forget_blocks();
        }
    }

    fn step(&mut self) {
        let layout = lock(&self.shared.layout).clone();
        if layout.sound != self.sound || layout.buffers != self.buffers {
            self.set_sound(layout.sound, layout.buffers.clone());
        }
        let apps = layout.shared(platform::can_share);
        let wants = layout.wants(&apps);
        if self.version != layout.version || self.shared_apps != apps {
            let private = layout.buses.iter().filter(|b| b.is_private()).map(|b| b.id.clone());
            let hidden = layout.hidden(&apps).map(|i| i.id.clone()).chain(private).collect();
            // never for a test, nor for a second one that leaves the devices alone
            let hearing = if self.only.is_some() { layout.hearing() } else { vec![] };
            let (cables, others) = (layout.cables(&apps), layout.microphone.clone());
            self.router.set(apps.clone(), hearing, others, &cables, layout.sound.rate, hidden);
            // Windows may just have refused one, without a change of the layout
            self.version = u64::MAX;
            self.shared_apps = apps;
        }
        self.keep(layout.kept_output());
        let mut devices = platform::devices().unwrap_or_default();
        let before = self.defaults.clone();
        // it was the system's for a moment only
        if let Some(chosen) = lock(&self.shared.output.chosen).take() {
            self.defaults[1] = Some(chosen);
        }
        real_defaults(&mut devices, &mut self.defaults);
        if self.defaults != before {
            save_defaults(&self.defaults);
        }
        let devices = devices;
        for (_, want) in &wants {
            if let What::Source(From::Device(d), _) | What::Output(d) = &want.what
                && let Some(device) = devices.iter().find(|x| x.problem.is_some() && (x.id == *d || x.name == *d))
            {
                platform::try_device(&device.id);
            }
        }
        self.listen(&layout);
        self.set_daws(&layout);
        self.shared.sendspin.set(&layout.offered());
        let mut sources = layout.inputs.iter().flat_map(|i| &i.sources);
        let listens = sources.any(|s| matches!(s.from, From::Vban(_))) || self.shared.vban.watched.load(Relaxed);
        self.shared.vban.listen(listens.then_some(layout.vban_port));
        self.shared.vban.send(layout.buses.iter().filter(|b| b.vban.sends()).map(|b| (b.id.as_str(), &b.vban)));
        for i in 0..self.slots.len() {
            let want = wants.iter().find(|(slot, _)| *slot == i).map(|(_, want)| want);
            let slot = &mut self.slots[i];
            if slot.want.as_ref().map(|w| &w.what) != want.map(|w| &w.what) {
                let name = want.map_or_else(String::new, |w| label(&w.what, &devices));
                *slot = Slot { name, patched: slot.patched, ..Default::default() };
                if want.is_some() && !layout.inputs.iter().flat_map(|l| &l.sources).any(|s| s.index == i) && i < SOURCES
                {
                    // nobody sees the level of a place that isn't the layout's
                    self.shared.controls.sources[i].reset();
                }
            }
            slot.want = want.cloned();
        }
        let kept = layout.kept_output().map(|i| i.id.as_str());
        let plugs: Vec<_> = wants.iter().map(|(i, want)| (*i, plug(*i, want, &devices, kept))).collect();
        self.change_over();
        for i in 0..self.lines.len() {
            let Some(line) = &mut self.lines[i] else { continue };
            if line.part != Part::InUse {
                continue;
            }
            let wanted = plugs.iter().any(|(_, plug)| plug.as_ref().is_ok_and(|p| p.0 == line.plug));
            let problem = line.stream.as_mut().and_then(|s| s.failure());
            if !wanted {
                self.close(i);
                self.lines[i] = None;
            } else if problem.is_some() {
                self.close(i);
                let Some(line) = &mut self.lines[i] else { continue };
                // whatever it is, it may work again at once
                (line.problem, line.retry) = (problem, None);
            }
        }
        for (i, plug) in plugs {
            let line = match plug {
                Ok((plug, name, stereo)) => {
                    let range = if plug.plays() { FEEDS..FEEDS + OUTPUTS } else { 0..FEEDS };
                    let same = |l: &Option<Line>| l.as_ref().is_some_and(|l| l.plug == plug && l.part == Part::InUse);
                    let mut places = range.clone();
                    // there are as many as sources, buses and inserts
                    let place =
                        places.find(|l| same(&self.lines[*l])).or(range.clone().find(|l| self.lines[*l].is_none()));
                    let line = place.map(|l| (l, &mut self.lines[l]));
                    let line = line.map(|(l, line)| {
                        let line = line.get_or_insert_with(|| Line::new(plug, stereo));
                        (line.name, line.stereo) = (name, stereo);
                        l
                    });
                    self.slots[i].problem = None;
                    line
                }
                Err(problem) => {
                    let daw = self.slots[i].want.as_ref().is_some_and(|w| w.what == What::Daw);
                    self.slots[i].problem = if daw { self.daw_problem.clone() } else { Some(problem) };
                    None
                }
            };
            self.slots[i].line = line;
        }
        if self.lines.iter().flatten().all(|l| l.stream.is_none()) {
            let chosen = layout.main.into_iter().chain(0..BUSES).filter_map(|b| self.slots[SOURCES + b].line);
            let main = chosen.filter_map(|l| self.lines[l].as_ref()).find(|l| matches!(l.plug, Plug::Output(_)));
            let sound = main.map_or(Sound::default(), |l| self.sound_of(&l.plug));
            self.shared.baton.start_with(sound.frames_at(self.sound.rate));
        }
        // after closing what's removed, and before opening what's new
        if self.version != layout.version || self.cables.is_some_and(|t| Instant::now() >= t) {
            self.set_cables(&layout);
            self.version = layout.version;
        }
        // most important first
        let mut order: Vec<usize> = vec![];
        for line in wants.iter().filter_map(|(i, _)| self.slots[*i].line) {
            if !order.contains(&line) {
                order.push(line);
            }
        }
        // so that it's the first to be opened
        let chosen = layout.main.and_then(|b| self.slots[SOURCES + b].line);
        if let Some(at) = order.iter().position(|l| Some(*l) == chosen) {
            order[..=at].rotate_right(1);
        }
        self.choose_clock(&layout, chosen, &order);
        for i in order {
            let clock = self.has_clock(i);
            if let Some(line) = self.lines[i].as_mut().filter(|l| l.stream.is_some()) {
                let old = line.direct != clock || line.stream.as_mut().is_some_and(Stream::is_old);
                let twice = match &line.plug {
                    Plug::Input(id) => platform::opens_twice(id),
                    Plug::App { .. } => true,
                    _ => false,
                };
                if old && twice {
                    self.open_beside(i);
                } else if old {
                    line.retry = None;
                    self.close(i);
                }
            }
            let due = |l: &&Line| l.stream.is_none() && l.retry.is_none_or(|t| Instant::now() >= t);
            let Some(plug) = self.lines[i].as_ref().filter(due).map(|l| l.plug.clone()) else { continue };
            let opened = self.open(i, &plug);
            let ours = plug.is_ours();
            if opened.is_err() && ours && self.cable_problem.is_none() {
                // the driver may have been restarted without them
                self.set_cables(&layout);
            }
            let why = self.cable_problem.clone().filter(|_| ours);
            let Some(line) = &mut self.lines[i] else { continue };
            match opened {
                Ok(()) => line.problem = None,
                Err(e) => {
                    // why the device isn't there says more than that it isn't
                    line.problem = why.or(Some(e));
                    line.retry = Some(Instant::now() + RETRY);
                }
            }
        }
        (0..self.slots.len()).for_each(|i| self.patch(i));
        self.set_converters(&layout);
        self.set_lags(&layout);
        lock(&self.shared.loudness).tidy(|place| {
            let controls = &self.shared.controls;
            let bus = place.checked_sub(INPUTS);
            bus.map_or(Strip::Input(place), Strip::Bus).loudness(controls)
        });
        lock(&self.shared.recorders).tidy(&self.shared.patch);
        while lock(&self.shared.patch).collect().is_some() {}
        self.report();
    }

    /// Finds out who's the clock, and passes that on if another main output was chosen, if the chosen one is back, or if
    /// there is none. The new one has to run already, so that nothing stops for a device that doesn't work.
    fn choose_clock(&mut self, layout: &Layout, chosen: Option<usize>, order: &[usize]) {
        let baton = self.shared.baton.clone();
        let leader = baton.leader();
        let leads = |l: &Option<Line>| l.as_ref().is_some_and(|l| l.stream.is_some() && l.opening == leader);
        let master = self.lines.iter().position(leads).filter(|_| leader != NOBODY);
        if master != self.master {
            self.master = master;
            let line = master.and_then(|m| self.lines[m].as_ref());
            *lock(&self.shared.main) =
                line.and_then(|l| l.stream.as_ref().map(|stream| (stream.activity.clone(), l.before)));
            self.forget_blocks();
        }
        // what only inserts go to can't be the clock: it isn't the main output of anything
        let of_bus = |l: usize| self.slots[SOURCES..SOURCES + BUSES].iter().any(|b| b.line == Some(l));
        let runs = |l: &usize| {
            let line = self.lines[*l].as_ref().filter(|l| matches!(l.plug, Plug::Output(_)));
            let frames = line.and_then(|l| l.stream.as_ref()).map(|s| s.activity.frames.load(Relaxed));
            of_bus(*l) && frames.is_some_and(|f| f > 0)
        };
        let first = || order.iter().copied().find(runs);
        let keeps = master.filter(|m| of_bus(*m));
        let heir = self.heir.map(|h| h.0).filter(runs);
        let next = match layout.main {
            Some(_) if chosen.as_ref().is_some_and(runs) => chosen,
            // without a choice, nothing changes by itself
            None if self.main.is_some() => first(),
            _ => heir.or(keeps).or_else(first),
        };
        self.main = layout.main;
        let next = next.filter(|n| Some(*n) != master);
        if next != self.heir.map(|h| h.0) {
            self.heir = next.map(|n| (n, Instant::now()));
            baton.expect(next.map_or(0, |n| self.block_of(n)));
        }
        let Some((next, since)) = self.heir else {
            if master.is_some() && keeps.is_none() {
                baton.release();
            }
            return;
        };
        // an input that has the clock's blocks needs a link first
        let bound = self.lines.iter().flatten().any(|l| l.direct && l.stream.is_some());
        let larger = self.block_of(next) > baton.block() + 2;
        if !bound && (!larger || since.elapsed() > ROOM || since.elapsed() > 2 * WARM && self.have_room()) {
            baton.pass_to(self.lines[next].as_ref().map_or(NOBODY, |l| l.opening));
        }
    }
    /// How many of the engine's frames a device's blocks have
    fn block_of(&self, line: usize) -> u32 {
        let stream = self.lines[line].as_ref().and_then(|l| l.stream.as_ref());
        stream.map_or(0, |s| (s.block as f64 * self.sound.rate as f64 / s.shape.rate as f64).ceil() as u32)
    }
    /// Whether all links have as much sound as they'd like
    fn have_room(&self) -> bool {
        let links =
            self.lines.iter().flatten().filter(|l| l.stream.is_some() && !l.direct).filter_map(|l| l.link.as_ref());
        links.into_iter().all(|l| l.delay() >= l.target() - self.sound.rate as f64 * 0.001)
    }
    /// How long nothing has to be looked at
    fn patience(&self) -> Duration {
        let starts = |l: &Line| match (&l.stream, &l.plug) {
            (Some(stream), Plug::Output(_)) => self.master.is_none() && stream.activity.frames.load(Relaxed) == 0,
            _ => l.part != Part::InUse,
        };
        let waits = self.heir.is_some_and(|(next, _)| self.block_of(next) > self.shared.baton.block() + 2);
        match self.lines.iter().flatten().any(starts) || self.shared.baton.next() != NOBODY || self.heir.is_some() {
            true if waits => 10 * SOON,
            true => SOON,
            false => CHECK,
        }
    }

    /// Opens an input again beside the one that's open. Later, it takes its place.
    fn open_beside(&mut self, i: usize) {
        let takes = |l: &Line| matches!(l.part, Part::Spare(old, _) if old == i);
        if self.lines.iter().flatten().any(takes) {
            return;
        }
        let free = (0..FEEDS).find(|l| self.lines[*l].is_none());
        let Some(line) = self.lines[i].as_mut().filter(|l| l.retry.is_none_or(|t| Instant::now() >= t)) else { return };
        let Some(free) = free else {
            line.retry = None;
            return self.close(i);
        };
        let (plug, name, stereo) = (line.plug.clone(), line.name.clone(), line.stereo);
        // should this one not work
        line.retry = Some(Instant::now() + RETRY);
        let part = Part::Spare(i, Instant::now());
        self.lines[free] = Some(Line { part, name, ..Line::new(plug.clone(), stereo) });
        if self.open(free, &plug).is_err() {
            self.lines[free] = None;
        }
    }
    /// Lets lines take the place of others, and closes those.
    fn change_over(&mut self) {
        for i in 0..FEEDS {
            let Some(line) = &mut self.lines[i] else { continue };
            match line.part {
                Part::InUse => {}
                Part::Leaving(until) if Instant::now() < until => {}
                Part::Leaving(_) => {
                    self.close(i);
                    self.lines[i] = None;
                }
                Part::Spare(old, since) => {
                    let fails = line.stream.as_mut().is_none_or(|s| s.failure().is_some());
                    let ready = line.stream.as_ref().is_some_and(|s| s.activity.frames.load(Relaxed) > 0);
                    let (plug, direct) = (line.plug.clone(), line.direct);
                    let same = |l: &&mut Line| l.plug == plug && l.part == Part::InUse;
                    let still = self.lines[old].as_mut().filter(same);
                    if fails || still.is_none() || direct != self.has_clock(i) {
                        self.close(i);
                        self.lines[i] = None;
                    } else if ready && since.elapsed() > WARM {
                        if let Some(old) = &mut self.lines[old] {
                            old.part = Part::Leaving(Instant::now() + OVERLAP);
                        }
                        if let Some(line) = &mut self.lines[i] {
                            line.part = Part::InUse;
                        }
                    }
                }
            }
        }
    }

    /// Gives the engine what it needs to play buses later.
    fn set_lags(&mut self, layout: &Layout) {
        // it fades out after it was turned off
        const KEEP: Duration = Duration::from_secs(1);
        let (now, controls) = (Instant::now(), &self.shared.controls);
        for bus in layout.buses.iter().map(|b| b.index).filter(|b| controls.buses[*b].lag.on.load(Relaxed)) {
            if let Some(last) = self.lags.get_mut(&bus) {
                *last = now;
                continue;
            }
            let line = Box::new(LagLine::new(self.sound.rate));
            if lock(&self.shared.patch).line(bus, Some(line)).is_ok() {
                self.lags.insert(bus, now);
            }
        }
        let patch = &self.shared.patch;
        self.lags.retain(|bus, last| now - *last < KEEP || lock(patch).line(*bus, None).is_err());
    }

    /// Gives the engine what it needs to make more or fewer channels.
    fn set_converters(&mut self, layout: &Layout) {
        // it may still be heard for a moment after it was turned off
        const KEEP: Duration = Duration::from_secs(1);
        let controls = &self.shared.controls;
        let inputs = layout.inputs.iter().map(|i| Strip::Input(i.index));
        let mut wanted = HashSet::new();
        for strip in inputs.chain(layout.buses.iter().map(|b| Strip::Bus(b.index))) {
            let to = layout.buses.iter().map(|b| b.index);
            let to = to.filter(|b| strip.routes(controls).mix(*b) != Mix::Plain);
            wanted.extend(to.map(|b| (strip.place(), Some(b))));
        }
        let buses = layout.buses.iter().filter(|b| controls.buses[b.index].outputs.adaptive());
        wanted.extend(buses.map(|b| (Strip::Bus(b.index).place(), None)));
        let now = Instant::now();
        for way in &wanted {
            if let Some(last) = self.converters.get_mut(way) {
                *last = now;
                continue;
            }
            let converter = Box::new(Converter::new(self.sound.rate));
            // the engine takes nothing while it doesn't run: then it's told later
            if lock(&self.shared.patch).converter(way.0, way.1, Some(converter)).is_ok() {
                self.converters.insert(*way, now);
            }
        }
        let patch = &self.shared.patch;
        self.converters.retain(|way, last| now - *last < KEEP || lock(patch).converter(way.0, way.1, None).is_err());
    }

    /// Tells the engine what a source or bus is connected to, if that has changed.
    fn patch(&mut self, i: usize) {
        let slot = &mut self.slots[i];
        if slot.want.as_ref().is_some_and(|w| w.what == What::Daw) || (DAWS..OFFERS).contains(&i) {
            return self.patch_daw(i);
        }
        // one that shares a line is heard through the slot that has it
        let is_bus = (SOURCES..SOURCES + BUSES).contains(&i);
        let shares = matches!(slot.want.as_ref().map(|w| &w.what), Some(What::Shared(..)));
        // a device that no program plays to brings nothing back, though it runs
        let left = matches!(slot.want.as_ref().map(|w| &w.what), Some(What::Apps(id)) if i >= RETURNS && !platform::is_played(id));
        let line = slot.line.filter(|_| !shares).and_then(|l| Some((l, self.lines[l].as_ref()?)));
        let connected = line.and_then(|(l, line)| Some((l, line, line.stream.as_ref()?.shape.channels)));
        let wanted = slot.want.as_ref().zip(connected).map(|(want, (l, line, channels))| {
            slot.name = line.name.clone();
            let using = using(want, channels, line.stereo);
            let crossed = is_bus.then(|| self.shared.controls.buses[i - SOURCES].outputs.get()).flatten();
            let goes = crossed.map_or_else(|| using.clone(), |m| m.channels());
            let missing: Vec<_> = goes.iter().filter(|c| **c >= channels).map(|c| (c + 1).to_string()).collect();
            slot.problem = (!missing.is_empty()).then(|| {
                let what = if brings(i) { "input" } else { "output" };
                format!("the device has no {what} {}", missing.join(" and "))
            });
            let tap = if brings(i) { Tap::from_device(&using, want.width) } else { Tap::to_device(want.width, &using) };
            slot.using = using.iter().map(|c| c + 1).collect();
            if slot.seen.is_none_or(|(opening, _)| opening != line.opening) {
                slot.seen = Some((line.opening, line.glitches()));
                slot.opened += 1;
                if i >= SENDS {
                    self.shared.controls.forget_delay((i - SENDS) % STRIPS);
                }
            }
            (l, want.strip, tap)
        });
        let wanted = wanted.filter(|_| !left);
        if left {
            slot.problem = Some(UNPLAYED.into());
        } else if slot.problem.as_deref() == Some(UNPLAYED) {
            slot.problem = None;
        }
        if wanted == slot.patched {
            // a matrix that says the same isn't needed, now that this is connected
            if is_bus && slot.want.is_some() && wanted.is_some() {
                let outputs = &self.shared.controls.buses[i - SOURCES].outputs;
                let using: Vec<_> = slot.using.iter().map(|c| c - 1).collect();
                let width = self.shared.controls.buses[i - SOURCES].width.channels();
                if outputs.get().is_some_and(|m| m.sounds_like(&Matrix::usual(width, &using))) {
                    outputs.set(None);
                }
            }
            return;
        }
        let mut patch = lock(&self.shared.patch);
        let done = connect(
            &mut patch,
            i,
            wanted.map(|(line, strip, tap)| (if brings(i) { line } else { line - FEEDS }, strip, tap)),
        );
        // the engine takes nothing while it doesn't run: then it's told later
        if done.is_ok() {
            slot.patched = wanted;
            if i >= SENDS {
                self.shared.controls.forget_delay((i - SENDS) % STRIPS);
            }
        }
    }

    /// The same for what's in music programs.
    fn patch_daw(&mut self, i: usize) {
        let joined = self.daw_joined && self.daw_problem.is_none();
        let slot = &mut self.slots[i];
        let line = if brings(i) { busmix_engine::FEEDS } else { busmix_engine::OUTPUTS } - 1;
        let left = i >= RETURNS && self.daw.as_ref().is_ok_and(|d| d.programs() == 0);
        if i >= SENDS {
            slot.problem = self.daw_problem.clone().or(left.then(|| UNPLAYED.into()));
        }
        let wanted = slot.want.as_ref().filter(|_| joined && !left).map(|want| {
            let places = using(want, busmix_daw_link::CHANNELS, [0, 1]);
            let tap =
                if brings(i) { Tap::from_device(&places, want.width) } else { Tap::to_device(want.width, &places) };
            (line, want.strip, tap)
        });
        if wanted == slot.patched {
            return;
        }
        let mut patch = lock(&self.shared.patch);
        if connect(&mut patch, i, wanted).is_ok() {
            slot.patched = wanted;
            if i >= SENDS {
                self.shared.controls.forget_delay((i - SENDS) % STRIPS);
            }
        }
    }

    /// Whether a line is the input of the device that's the clock, so that both have the same blocks.
    fn has_clock(&self, i: usize) -> bool {
        // one that's about to leave has nobody with its blocks
        let master = self.master.filter(|_| self.heir.is_none()).and_then(|m| self.lines[m].as_ref());
        match (self.lines[i].as_ref().map(|l| &l.plug), master.map(|m| (&m.plug, m.stream.as_ref()))) {
            (Some(Plug::Input(input)), Some((Plug::Output(output), Some(stream)))) => {
                input == output && stream.shape.rate == self.sound.rate
            }
            _ => false,
        }
    }

    fn close(&mut self, i: usize) {
        let Some(line) = &mut self.lines[i] else { return };
        for slot in self.slots.iter_mut().filter(|s| s.line == Some(i)) {
            if let Some((_, before)) = slot.seen.take_if(|(opening, _)| *opening == line.opening) {
                slot.glitches += line.glitches() - before;
            }
        }
        let was_open = line.stream.take().is_some();
        line.link = None;
        // until now, somebody stood in
        self.shared.baton.leave(line.opening);
        if self.master == Some(i) {
            self.master = None;
            *lock(&self.shared.main) = None;
        }
        if was_open {
            // if the engine doesn't take it, the link just stays silent until it's replaced
            let mut patch = lock(&self.shared.patch);
            let _ = if i < FEEDS { patch.feed(i, None) } else { patch.output(i - FEEDS, None) };
        }
    }

    fn open(&mut self, i: usize, plug: &Plug) -> Result<()> {
        self.openings += 1;
        let (sound, opening) = (self.sound_of(plug), self.openings);
        let busy = |e| format!("the mixer isn't running: {e:?}");
        let link;
        let clock = self.has_clock(i);
        let mut before = 0.0;
        let stream = if matches!(plug, Plug::Output(_)) {
            let (shared, output) = (self.shared.clone(), i - FEEDS);
            let mut sender = None;
            let make = |shape: Shape| -> OutputFn {
                let (s, receiver) = link_wide(sound.rate, shape.rate, shape.pairs());
                sender = Some(s);
                let (rates, conductor) = ((sound.rate, shape.rate), shared.conductor.clone());
                let mut player = Player::new(opening, output, rates, receiver, conductor, shared.baton.clone());
                before = player.delay() as f64 / sound.rate as f64 * 1e9;
                Box::new(move |out, now| player.play(out, now))
            };
            let stream = open_output(plug, sound, make)?;
            let sender = sender.ok_or("the device didn't start")?;
            link = Some(sender.stats());
            lock(&self.shared.patch).output(output, Some(sender)).map_err(busy)?;
            stream
        } else if plug.plays() {
            // it has its own clock
            let mut sender = None;
            let make = |shape: Shape| -> OutputFn {
                let (s, mut receiver) = link_wide(sound.rate, shape.rate, shape.pairs());
                sender = Some(s);
                Box::new(move |out, now| receiver.pull(out, now))
            };
            let stream = match plug {
                Plug::Sendspin(id, _) => sendspin::source(self.shared.sendspin.sound(id)?, make)?,
                Plug::Sent(id, channels) => self.shared.vban.source_of(id, sound.rate, *channels, make)?,
                _ => open_output(plug, sound, make)?,
            };
            let sender = sender.ok_or("the device didn't start")?;
            link = Some(sender.stats());
            lock(&self.shared.patch).output(i - FEEDS, Some(sender)).map_err(busy)?;
            stream
        } else {
            let mut receiver = None;
            let stats = Arc::new(OnceLock::<LinkStats>::new());
            let make = |shape: Shape| -> InputFn {
                let (mut sender, r) = match clock {
                    true => direct(sound.rate, shape.pairs()),
                    false => link_wide(shape.rate, sound.rate, shape.pairs()),
                };
                let _ = stats.set(r.stats());
                receiver = Some(r);
                Box::new(move |frames, now| sender.push(frames.iter().copied(), now))
            };
            let stream = match plug {
                Plug::Sendspin(id, _) => {
                    let (shared, stats) = (self.shared.clone(), stats.clone());
                    let latency = move || {
                        let link = stats.get().map(LinkStats::target).filter(|l| *l > 0.0)?;
                        Some(link / busmix_sendspin::RATE as f64 * 1e9 + shared.heard_in()?)
                    };
                    sendspin::player(self.shared.sendspin.sound(id)?, latency, make)?
                }
                Plug::Arriving(stream, source) => self.shared.vban.open(stream, *source, make)?,
                _ => open_input(plug, sound, make)?,
            };
            let receiver = receiver.ok_or("the device didn't start")?;
            link = Some(receiver.stats());
            lock(&self.shared.patch).feed(i, Some(receiver)).map_err(busy)?;
            stream
        };
        if let Some(line) = &mut self.lines[i] {
            (line.stream, line.link, line.opening) = (Some(stream), link, opening);
            (line.sound, line.direct, line.before) = (sound, clock, before);
        }
        Ok(())
    }

    fn report(&self) {
        // what's wrong with a bus in DAWs is wrong with the bus
        let daw = |i: usize| {
            let bus = (SOURCES..SOURCES + BUSES).contains(&i);
            bus.then(|| self.slots[i + BUSES].problem.clone()).flatten()
        };
        let one = |i: usize| {
            let slot = &self.slots[i];
            let line = slot.line.and_then(|l| self.lines[l].as_ref());
            let (stream, link) = (line.and_then(|l| l.stream.as_ref()), line.and_then(|l| l.link.as_ref()));
            let rate = stream.map_or(0, |s| s.shape.rate);
            // it has a link only for when it isn't the clock any more
            let leads = slot.line.is_some() && slot.line == self.master;
            let link_rate = if brings(i) { rate } else { self.sound.rate };
            let network = line.and_then(|l| match &l.plug {
                Plug::Sendspin(id, _) => self.shared.sendspin.status(id).problem,
                Plug::Arriving(stream, _) => self.shared.vban.problem(stream),
                _ => None,
            });
            let since = line.zip(slot.seen).filter(|(l, _)| l.stream.is_some());
            SlotStatus {
                unused: slot.want.is_none(),
                device: line.and_then(|l| l.plug.device().cloned()),
                name: slot.name.clone(),
                problem: slot.problem.clone().or(line.and_then(|l| l.problem.clone())).or(network).or(daw(i)),
                rate,
                channels: stream.map_or(0, |s| s.shape.channels),
                using: slot.using.clone(),
                stereo: line.map_or([0, 1], |l| l.stereo),
                block: stream.map_or(0, |s| s.block),
                blocks: stream.map_or([0; 2], |s| s.blocks),
                frames: stream.map_or(0, |s| s.activity.frames.load(Relaxed)),
                silent: brings(i) && stream.is_some_and(|s| !s.activity.heard.load(Relaxed)),
                glitches: slot.glitches + since.map_or(0, |(line, (_, before))| line.glitches() - before),
                drift_ppm: link.map_or(0.0, |l| l.drift_ppm()),
                delay_ms: link.filter(|_| !leads).map_or(0.0, |l| l.delay() / link_rate.max(1) as f64 * 1e3),
                opened: slot.opened,
            }
        };
        *lock(&self.shared.status) = Status {
            sources: (0..SOURCES).map(one).collect(),
            buses: (SOURCES..SOURCES + BUSES).map(one).collect(),
            sends: (SENDS..RETURNS).map(one).collect(),
            returns: (RETURNS..SLOTS).map(one).collect(),
            // several can share it
            master: self
                .master
                .or(self.heir.map(|h| h.0))
                .and_then(|m| self.main.into_iter().chain(0..BUSES).find(|b| self.slots[SOURCES + b].line == Some(m))),
            cables: self.cable_problem.clone(),
            daws: self.daw.as_ref().map_or((0, 0), |d| (d.programs(), d.late())),
        };
    }
}

fn open_input(plug: &Plug, sound: Sound, make: impl FnOnce(Shape) -> InputFn) -> Result<Stream> {
    match plug {
        Plug::Input(id) => platform::open_input(id, sound, make),
        Plug::App { id, direct } => platform::open_app(id, !direct, sound, make),
        Plug::Apps(id, channels, volume) => platform::open_virtual_output(id, *channels, *volume, sound, make),
        Plug::Tone(hz) => Ok(clock::tone(*hz, sound.rate, make)),
        _ => Err("it can't be recorded".into()),
    }
}
fn open_output(plug: &Plug, sound: Sound, make: impl FnOnce(Shape) -> OutputFn) -> Result<Stream> {
    match plug {
        Plug::Output(id) => platform::open_output(id, sound, make),
        Plug::Microphone(id, channels) => platform::open_virtual_microphone(id, *channels, sound, make),
        _ => Err("it can't play".into()),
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
            stereo_inputs: [0, 1],
            stereo_outputs: [0, 1],
            rate: 48_000,
            default_input: false,
            default_output: default,
            own,
            built_in: false,
            problem: None,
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

    #[test]
    fn applications_share_the_output_of_their_input() {
        let app = |index, name: &str, direct| SourcePlace {
            index,
            from: From::App(name.into()),
            channels: vec![],
            direct,
            delay: 20,
        };
        let output = SourcePlace { index: 5, from: From::Output, channels: vec![], direct: false, delay: 20 };
        let input = |index: usize, id: &str, sources: Vec<SourcePlace>| InputPlace {
            index,
            id: id.into(),
            number: index as u32 + 1,
            name: id.to_uppercase(),
            channels: 2,
            sources,
            detour: DetourPlace::default(),
            plugins: vec![],
        };
        let music = input(0, "music", vec![output, app(0, "a.exe", false), app(1, "b.exe", true)]);
        let games = input(1, "games", vec![app(2, "c.exe", false), app(3, "d.exe", false), app(4, "A.exe", false)]);
        let layout = Layout { inputs: vec![music, games], ..Default::default() };

        let shared = layout.shared(|_| true);
        // not the one that's heard directly, nor a second time
        let all: Vec<_> = shared.iter().map(|s| (s.app.as_str(), s.cable.as_str(), s.source)).collect();
        assert_eq!(all, [("a.exe", "music", 0), ("c.exe", "games", 2), ("d.exe", "games", 3)]);
        let ids = |shared: &[Routed]| layout.cables(shared).into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(&shared), ["music", "games"]);
        assert_eq!(layout.hidden(&shared).map(|i| i.id.as_str()).collect::<Vec<_>>(), ["games"]);

        let wants = layout.wants(&shared);
        let what = |slot: usize| wants.iter().find(|(s, _)| *s == slot).map(|(_, w)| w.what.clone());
        assert_eq!(what(0), Some(What::Shared("a.exe".into(), "music".into())));
        assert_eq!(what(1), Some(What::Source(From::App("b.exe".into()), true)));
        assert_eq!(what(4), Some(What::Source(From::App("A.exe".into()), false)));
        // each output is heard once, also the one that isn't a source
        assert_eq!(what(5), Some(What::Apps("music".into())));
        assert_eq!(what(SOURCES - 1), Some(What::Apps("games".into())));
        assert_eq!(wants.len(), 7);

        // where they can't, nothing is different
        let none = layout.shared(|_| false);
        assert!(none.is_empty());
        assert_eq!(ids(&none), ["music"]);
        assert_eq!(layout.wants(&none).len(), 6);
    }

    #[test]
    fn applications_record_a_bus() {
        let bus = |id: &str| Bus::new(id.into(), id.to_uppercase());
        let config = Config { buses: vec![bus("call"), bus("film")], ..Default::default() };
        let session = Session::start(&config, None).unwrap();
        let heard = |b: usize| session.layout().bus(b).unwrap().heard_by.clone();
        let needs = || {
            let layout = session.layout();
            let cables: Vec<_> = layout.cables(&[]).into_iter().map(|c| (c.id, c.microphone)).collect();
            (cables, layout.wants(&[]).into_iter().map(|(slot, w)| (slot, w.what)).collect::<Vec<_>>())
        };
        assert_eq!(needs(), (vec![], vec![]));
        session.set_heard_by(0, "chat.exe", true).unwrap();
        session.set_heard_by(0, "calls.exe", true).unwrap();
        session.set_heard_by(0, "Chat.exe", true).unwrap();
        assert_eq!(heard(0), ["calls.exe", "Chat.exe"], "each is there once");
        let microphone = (vec![("call".into(), true)], vec![(SOURCES, What::Microphone("call".into()))]);
        assert_eq!(needs(), microphone);
        assert!(session.layout().bus(0).unwrap().is_private());
        session.set_goes(0, Goes::Virtual { microphone: true, daw: false });
        assert_eq!(needs(), microphone, "others need no second one");
        assert!(!session.layout().bus(0).unwrap().is_private());

        // to another one, and back
        let before = session.config();
        assert_eq!(before.buses[0].heard_by, ["calls.exe", "Chat.exe"]);
        assert_eq!(Config::parse(&toml::to_string(&before).unwrap()).unwrap(), before);
        session.set_heard_by(1, "chat.exe", true).unwrap();
        assert_eq!((heard(0), heard(1)), (vec!["calls.exe".into()], vec!["chat.exe".into()]));
        let after = session.config();
        session.apply(&before, 0.0).unwrap();
        assert_eq!(session.config(), before);
        session.apply(&after, 0.0).unwrap();
        assert_eq!(session.config(), after);
        session.set_heard_by(0, "chat.exe", false).unwrap();
        assert_eq!(heard(1), ["chat.exe"], "only from that one");

        // what all others record
        let usual = session.config();
        session.set_microphone(Some("desk".into()));
        let after = session.config();
        assert_eq!(after.microphone.as_deref(), Some("desk"));
        assert_eq!(Config::parse(&toml::to_string(&after).unwrap()).unwrap(), after);
        assert_eq!(Session::start(&after, None).unwrap().config(), after);
        session.apply(&usual, 0.0).unwrap();
        assert_eq!(session.config(), usual);

        let copy = session.duplicate_bus(1).unwrap();
        assert!(heard(copy).is_empty());
        session.set_goes(1, Goes::Device("busmix-none".into()));
        assert!(heard(1).is_empty() && session.set_heard_by(1, "chat.exe", true).is_err());

        let mut twice = before.clone();
        twice.buses[1].heard_by = vec!["CHAT.EXE".into()];
        assert!(twice.check().is_err());
    }

    #[test]
    fn both_ends_of_an_insert_have_places() {
        let insert = |id: &str, detour| {
            let config = config::Input { detour, ..config::Input::new(id.into(), id.to_uppercase()) };
            Config { inputs: vec![config], buses: vec![Bus::new("b".into(), "B".into())], ..Default::default() }
        };
        let through = |detour: Detour| {
            let session = Session::start(&insert("voice", detour), None).unwrap();
            let layout = session.layout();
            let wants = layout.wants(&[]);
            (layout.cables(&[]), wants, layout, session)
        };
        let (cables, wants, ..) = through(Detour::default());
        assert!(cables.is_empty() && wants.is_empty());

        let device =
            Detour { output: Some("out".into()), outputs: vec![3, 4], input: Some("in".into()), ..Default::default() };
        let (cables, wants, ..) = through(device);
        assert!(cables.is_empty());
        let [(SENDS, out), (RETURNS, back)] = &wants[..] else { panic!("{wants:?}") };
        assert_eq!((&out.what, &out.channels), (&What::Output("out".into()), &vec![3, 4]));
        assert_eq!(back.what, What::Source(From::Device("in".into()), false));

        let (cables, wants, _, session) = through(Detour { daw: true, ..Default::default() });
        assert_eq!(wants.iter().map(|w| w.0).collect::<Vec<_>>(), [SENDS, RETURNS]);
        if ASIO {
            assert!(cables.is_empty());
            assert!(wants.iter().all(|(_, w)| w.what == What::Daw && w.channels == [1, 2]));
        } else {
            let seen: Vec<_> = cables.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.microphone)).collect();
            assert_eq!(seen, [("voice-send", "VOICE send", true), ("voice-return", "VOICE return", false)]);
        }
        // a copy has none, and a wide strip can't use it
        let copy = session.duplicate_input(0).unwrap();
        assert!(session.layout().input(copy).unwrap().detour.is_empty());
        session.set_channels(Strip::Input(0), 4).unwrap();
        assert!(session.layout().wants(&[]).is_empty() && session.layout().cables(&[]).is_empty());
        let place = DetourPlace { daw: true, ..Default::default() };
        assert!(session.set_detour(Strip::Input(0), place.clone()).is_err());
        session.set_detour(Strip::Bus(0), place).unwrap();
        assert_eq!(session.layout().wants(&[])[0].0, SENDS + INPUTS);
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

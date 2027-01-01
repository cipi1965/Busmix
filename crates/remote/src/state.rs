//! What controllers are told about the mixer.

use busmix_io::Strip as Of;
use busmix_io::engine::{Controls, Lag, Level, Measured};
use busmix_io::{
    BusPlace, Condition, Conversion, Crossing, From, InputPlace, Layout, PluginPlace, RecorderStatus, Session,
    SlotStatus, SourcePlace, crossings,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct State {
    pub rate: u32,
    pub buffer: u32,
    /// How far up the faders of strips go, in dB
    pub most: f32,
    pub inputs: Vec<Strip>,
    pub buses: Vec<Strip>,
    pub scenes: Vec<Scene>,
}

/// What the mixer can be set to at once
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Scene {
    pub id: String,
    pub name: String,
    /// The last one that was. What was changed since isn't told.
    pub chosen: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Strip {
    pub id: String,
    pub name: String,
    /// In dB; -60 is silence
    pub level: f32,
    pub mute: bool,
    /// 2, 4, 6 or 8
    pub channels: usize,
    /// Only inputs have the next three
    #[serde(skip_serializing_if = "Option::is_none")]
    pub solo: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<Source>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effects: Option<Effects>,
    /// Those of a bus. They have another name because controllers know inputs by theirs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bus_effects: Option<Effects>,
    /// Whether a bus plays to a device
    #[serde(skip_serializing_if = "Option::is_none")]
    pub physical: Option<bool>,
    /// How much later a bus plays
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delay: Option<Delay>,
    pub loudness: Loudness,
    /// Only recorders have it
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording: Option<Recording>,
    /// By the ID of the bus
    pub sends: BTreeMap<String, Send>,
    pub plugins: Vec<Plugin>,
    /// Why it isn't running
    pub problem: Option<String>,
}

/// In milliseconds
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Delay {
    pub on: bool,
    pub all: f32,
    /// More for each channel
    pub channels: Vec<f32>,
}

impl Delay {
    fn of(lag: &Lag, channels: usize) -> Self {
        let channels = lag.channels[..channels].iter().map(|c| round(c.get())).collect();
        Self { on: lag.on.load(Relaxed), all: round(lag.all.get()), channels }
    }
}

/// What's measured comes with the meters.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Loudness {
    /// Whether the whole programme is measured now
    pub on: bool,
    /// In LUFS
    pub target: Option<f32>,
}

/// A file that a recorder writes, or the last one
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Recording {
    pub on: bool,
    pub seconds: u64,
    /// Without its folder
    pub file: Option<String>,
    /// Why it couldn't start, or go on
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Send {
    pub on: bool,
    pub level: f32,
    /// Which channels go where. Not there if that's 1 to 1 and 2 to 2, and there are no others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crossings: Option<Vec<Crossing>>,
    /// How they become more or fewer, if they aren't only added up. With more, the crossings are the speakers' levels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversion: Option<Conversion>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub level: f32,
    pub mute: bool,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Effects {
    pub noise: bool,
    /// Only inputs have one
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<bool>,
    pub equalizer: bool,
    pub compressor: bool,
    pub ducking: bool,
    /// Only buses have one
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limiter: Option<bool>,
}

impl Effects {
    fn of(effects: &busmix_io::engine::Effects, input: bool) -> Self {
        let on = |switch: &AtomicBool| switch.load(Relaxed);
        Self {
            noise: on(&effects.noise.on),
            gate: input.then(|| on(&effects.gate.on)),
            equalizer: on(&effects.equalizer.on),
            compressor: on(&effects.compressor.on),
            ducking: on(&effects.ducking.on),
            limiter: (!input).then(|| on(&effects.limiter.on)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub on: bool,
    pub problem: Option<String>,
}

/// As the window shows levels
fn round(db: f32) -> f32 {
    // without a minus for zero
    (db * 10.0).round() / 10.0 + 0.0
}

/// Not the ID in the setup: that's for the system, and nothing to read or type.
pub fn input_id(input: &InputPlace) -> String {
    format!("input{}", input.number)
}
pub fn bus_id(bus: &BusPlace) -> String {
    format!("{}{}", if bus.goes.is_physical() { "physical" } else { "virtual" }, bus.number)
}

/// A source has no ID in the setup, but it's only once in an input.
pub fn source_id(from: &From) -> String {
    match from {
        From::App(id) => format!("app:{id}"),
        From::Device(id) => format!("device:{id}"),
        From::Output => "output".into(),
        From::Daw => "daw".into(),
        From::Sendspin => "sendspin".into(),
        From::Vban(stream) => format!("vban:{}:{}", stream.address, stream.name),
        From::Tone(hz) => format!("tone:{hz}"),
    }
}

/// The maker's IDs. The second of the same kind on a strip has "#2" after it.
pub fn plugin_ids(plugins: &[PluginPlace]) -> Vec<String> {
    let id = |(n, p): (usize, &PluginPlace)| match plugins[..n].iter().filter(|q| q.id == p.id).count() {
        0 => p.id.clone(),
        before => format!("{}#{}", p.id, before + 1),
    };
    plugins.iter().enumerate().map(id).collect()
}

impl State {
    pub fn of(session: &Session) -> Self {
        let (layout, status, controls) = (session.layout(), session.status(), session.controls());
        let conditions = session.plugin_status().plugins;
        // an application that isn't open is no problem, but good to know all the same
        let problem = |slot: Option<&SlotStatus>| slot.and_then(|s| s.problem.clone());
        let plugins = |plugins: &[PluginPlace]| {
            let ids = plugin_ids(plugins).into_iter().zip(plugins);
            ids.map(|(id, p)| Plugin {
                id,
                name: p.name.clone(),
                on: p.on,
                problem: match conditions.get(&p.key) {
                    Some(Condition::Failed(why)) => Some(why.clone()),
                    Some(Condition::Missing) => Some("not on this computer".into()),
                    Some(Condition::GaveUp) => Some("stopped working too often".into()),
                    Some(Condition::Again) => Some("starting again".into()),
                    _ => None,
                },
            })
            .collect()
        };
        let source = |s: &SourcePlace| {
            let (slot, level) = (status.sources.get(s.index), &controls.sources[s.index]);
            let id = source_id(&s.from);
            let name = match (&s.from, slot) {
                (From::Output, _) => "Output in apps".into(),
                (From::Daw, _) => "Output in DAWs".into(),
                (From::Sendspin, _) => "Sendspin".into(),
                (_, Some(slot)) if !slot.name.is_empty() => slot.name.clone(),
                (From::App(name) | From::Device(name), _) => name.clone(),
                (From::Vban(stream), _) => stream.name.clone(),
                (From::Tone(hz), _) => format!("{hz} Hz tone"),
            };
            Source { id, name, level: round(level.db()), mute: level.mute.load(Relaxed), problem: problem(slot) }
        };
        let loudness = |of: Of| Loudness { on: session.is_measured(of), target: of.loudness(controls).target() };
        let inputs = layout.inputs.iter().map(|i| {
            let strip = &controls.inputs[i.index];
            Strip {
                solo: Some(strip.solo.load(Relaxed)),
                effects: Some(Effects::of(&strip.effects, true)),
                sources: Some(i.sources.iter().map(source).collect()),
                plugins: plugins(&i.plugins),
                ..Strip::new(
                    input_id(i),
                    &i.name,
                    &strip.level,
                    i.channels,
                    sends(&layout, controls, Of::Input(i.index)),
                    loudness(Of::Input(i.index)),
                )
            }
        });
        let buses = layout.buses.iter().map(|b| {
            let bus = &controls.buses[b.index];
            Strip {
                physical: Some(b.goes.is_physical()),
                bus_effects: Some(Effects::of(&bus.effects, false)),
                plugins: plugins(&b.plugins),
                problem: problem(status.buses.get(b.index)),
                recording: b.recorder.is_some().then(|| recording(session.recorder(b.index))),
                delay: Some(Delay::of(&bus.lag, b.channels)),
                ..Strip::new(
                    bus_id(b),
                    &b.name,
                    &bus.level,
                    b.channels,
                    sends(&layout, controls, Of::Bus(b.index)),
                    loudness(Of::Bus(b.index)),
                )
            }
        });
        let scenes = layout.scenes.iter();
        let scenes = scenes.map(|s| Scene { id: s.id.clone(), name: s.name.clone(), chosen: s.chosen });
        Self {
            rate: layout.sound.rate,
            buffer: layout.sound.buffer,
            most: controls.most(),
            inputs: inputs.collect(),
            buses: buses.collect(),
            scenes: scenes.collect(),
        }
    }

    /// The strips that are different in `new`. None if there are others, or in another order.
    pub fn changes(&self, new: &Self) -> Option<Changes> {
        let ids = |s: &[Strip], n: &[Strip]| s.len() == n.len() && s.iter().zip(n).all(|(a, b)| a.id == b.id);
        if (self.rate, self.buffer, self.most) != (new.rate, new.buffer, new.most)
            || self.scenes != new.scenes
            || !ids(&self.inputs, &new.inputs)
            || !ids(&self.buses, &new.buses)
        {
            return None;
        }
        let changed = |old: &[Strip], new: &[Strip]| -> Vec<Strip> {
            old.iter().zip(new).filter(|(a, b)| a != b).map(|(_, b)| b.clone()).collect()
        };
        Some(Changes { inputs: changed(&self.inputs, &new.inputs), buses: changed(&self.buses, &new.buses) })
    }
}

#[derive(Debug, Serialize)]
pub struct Changes {
    pub inputs: Vec<Strip>,
    pub buses: Vec<Strip>,
}

fn recording(status: RecorderStatus) -> Recording {
    let file = status.file.as_deref().and_then(|f| f.file_name()).map(|f| f.to_string_lossy().into());
    Recording { on: status.recording, seconds: status.length.as_secs(), file, problem: status.problem }
}

fn sends(layout: &Layout, controls: &Controls, from: Of) -> BTreeMap<String, Send> {
    let routes = from.routes(controls);
    let others = layout.buses.iter().filter(|b| Of::Bus(b.index) != from);
    let send = |b: &BusPlace| {
        let on = match from {
            Of::Input(i) => controls.inputs[i].routed(b.index),
            Of::Bus(i) => controls.buses[i].routed(b.index),
        };
        let plain = layout.channels(from) == 2 && b.channels == 2 && routes.grid(b.index).is_none();
        let crossings = (!plain).then(|| crossings(&layout.grid(controls, from, b.index)));
        Send { on, level: round(routes.db(b.index)), crossings, conversion: Conversion::of(routes, b.index) }
    };
    others.map(|b| (bus_id(b), send(b))).collect()
}

impl Strip {
    fn new(
        id: String,
        name: &str,
        level: &Level,
        channels: usize,
        sends: BTreeMap<String, Send>,
        loudness: Loudness,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            level: round(level.db()),
            mute: level.mute.load(Relaxed),
            channels,
            solo: None,
            sources: None,
            effects: None,
            bus_effects: None,
            physical: None,
            delay: None,
            loudness,
            recording: None,
            sends,
            plugins: vec![],
            problem: None,
        }
    }
}

/// The loudest on each channel since the last time, in dB, by strip
#[derive(Clone, Debug, Default, Serialize)]
pub struct Meters {
    pub inputs: BTreeMap<String, Vec<f32>>,
    pub buses: BTreeMap<String, Vec<f32>>,
    /// Of all strips that are or were measured
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub loudness: BTreeMap<String, Programme>,
}

/// How loud a strip's whole programme is, in LUFS. None while it's silent or too short.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Programme {
    pub seconds: u64,
    pub integrated: Option<f32>,
    pub short: Option<f32>,
    pub momentary: Option<f32>,
    /// In LU
    pub range: Option<f32>,
    /// In dBTP
    pub peak: Option<f32>,
}

impl Programme {
    fn of(m: Measured) -> Option<Self> {
        (m.on || m.seconds > 0.0).then(|| Self {
            seconds: m.seconds as u64,
            integrated: m.integrated.map(round),
            short: m.short.map(round),
            momentary: m.momentary.map(round),
            range: m.range.map(round),
            peak: m.peak.map(round),
        })
    }
}

impl Meters {
    pub fn take(session: &Session) -> Self {
        let (layout, controls) = (session.layout(), session.controls());
        let peaks = |l: &Level, channels: usize| {
            let peaks = l.take_remote_peaks().into_iter().take(channels);
            peaks.map(|p| round((20.0 * p.log10()).max(Level::MIN_DB))).collect()
        };
        let inputs = layout.inputs.iter().map(|i| (input_id(i), Of::Input(i.index)));
        let all = inputs.chain(layout.buses.iter().map(|b| (bus_id(b), Of::Bus(b.index))));
        Self {
            loudness: all.filter_map(|(id, of)| Some((id, Programme::of(session.loudness(of))?))).collect(),
            inputs: layout
                .inputs
                .iter()
                .map(|i| (input_id(i), peaks(&controls.inputs[i.index].level, i.channels)))
                .collect(),
            buses: layout
                .buses
                .iter()
                .map(|b| (bus_id(b), peaks(&controls.buses[b.index].level, b.channels)))
                .collect(),
        }
    }
}

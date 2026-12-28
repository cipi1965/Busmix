//! What controllers are told about the mixer.

use busmix_io::engine::{Level, Routes};
use busmix_io::{BusPlace, Condition, From, InputPlace, Layout, PluginPlace, Session, SlotStatus, SourcePlace};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct State {
    pub rate: u32,
    pub buffer: u32,
    pub inputs: Vec<Strip>,
    pub buses: Vec<Strip>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Strip {
    pub id: String,
    pub name: String,
    /// In dB; -60 is silence
    pub level: f32,
    pub mute: bool,
    /// Only inputs have the next three
    #[serde(skip_serializing_if = "Option::is_none")]
    pub solo: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<Source>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effects: Option<Effects>,
    /// Whether a bus plays to a device
    #[serde(skip_serializing_if = "Option::is_none")]
    pub physical: Option<bool>,
    /// By the ID of the bus
    pub sends: BTreeMap<String, Send>,
    pub plugins: Vec<Plugin>,
    /// Why it isn't running
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Send {
    pub on: bool,
    pub level: f32,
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
    pub gate: bool,
    pub equalizer: bool,
    pub compressor: bool,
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
                (_, Some(slot)) if !slot.name.is_empty() => slot.name.clone(),
                (From::App(name) | From::Device(name), _) => name.clone(),
                (From::Tone(hz), _) => format!("{hz} Hz tone"),
            };
            Source { id, name, level: round(level.db()), mute: level.mute.load(Relaxed), problem: problem(slot) }
        };
        let inputs = layout.inputs.iter().map(|i| {
            let strip = &controls.inputs[i.index];
            let on = &strip.effects;
            Strip {
                solo: Some(strip.solo.load(Relaxed)),
                sources: Some(i.sources.iter().map(source).collect()),
                effects: Some(Effects {
                    gate: on.gate.on.load(Relaxed),
                    equalizer: on.equalizer.on.load(Relaxed),
                    compressor: on.compressor.on.load(Relaxed),
                }),
                plugins: plugins(&i.plugins),
                ..Strip::new(
                    input_id(i),
                    &i.name,
                    &strip.level,
                    sends(&layout, &strip.routes, |b| strip.routed(b), None),
                )
            }
        });
        let buses = layout.buses.iter().map(|b| {
            let bus = &controls.buses[b.index];
            Strip {
                physical: Some(b.goes.is_physical()),
                plugins: plugins(&b.plugins),
                problem: problem(status.buses.get(b.index)),
                ..Strip::new(
                    bus_id(b),
                    &b.name,
                    &bus.level,
                    sends(&layout, &bus.routes, |t| bus.routed(t), Some(b.index)),
                )
            }
        });
        Self { rate: layout.sound.rate, buffer: layout.sound.buffer, inputs: inputs.collect(), buses: buses.collect() }
    }

    /// The strips that are different in `new`. None if there are others, or in another order.
    pub fn changes(&self, new: &Self) -> Option<Changes> {
        let ids = |s: &[Strip], n: &[Strip]| s.len() == n.len() && s.iter().zip(n).all(|(a, b)| a.id == b.id);
        if (self.rate, self.buffer) != (new.rate, new.buffer)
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

fn sends(
    layout: &Layout,
    routes: &Routes,
    routed: impl Fn(usize) -> bool,
    own: Option<usize>,
) -> BTreeMap<String, Send> {
    let others = layout.buses.iter().filter(|b| Some(b.index) != own);
    others.map(|b| (bus_id(b), Send { on: routed(b.index), level: round(routes.db(b.index)) })).collect()
}

impl Strip {
    fn new(id: String, name: &str, level: &Level, sends: BTreeMap<String, Send>) -> Self {
        Self {
            id,
            name: name.into(),
            level: round(level.db()),
            mute: level.mute.load(Relaxed),
            solo: None,
            sources: None,
            effects: None,
            physical: None,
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
}

impl Meters {
    pub fn take(session: &Session) -> Self {
        let (layout, controls) = (session.layout(), session.controls());
        let peaks = |l: &Level, channels: usize| {
            let peaks = l.take_remote_peaks().into_iter().take(channels);
            peaks.map(|p| round((20.0 * p.log10()).max(Level::MIN_DB))).collect()
        };
        Self {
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

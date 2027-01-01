//! Scenes: how the mixer was set, to have it like that again. Strips, sources and devices aren't part of them.

use crate::config::{Bus, Config, Conversion, Crossing, Delay, Input, check_name};
use crate::{Compressor, Ducking, Equalizer, Gate, Limiter, NoiseRemoval, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}
fn yes() -> bool {
    true
}
fn is_on(on: &bool) -> bool {
    *on
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    /// Never changes
    pub id: String,
    pub name: String,
    /// Whether it sets levels, mute and solo
    #[serde(default = "yes", skip_serializing_if = "is_on")]
    pub levels: bool,
    /// Whether it sets where strips go
    #[serde(default = "yes", skip_serializing_if = "is_on")]
    pub routes: bool,
    /// Whether it sets effects, and delays of buses
    #[serde(default = "yes", skip_serializing_if = "is_on")]
    pub effects: bool,
    /// The seconds in which levels get there
    #[serde(default, skip_serializing_if = "is_default")]
    pub fade: f32,
    /// It's the one that was chosen last
    #[serde(default, skip_serializing_if = "is_default")]
    pub chosen: bool,
    /// All of it is kept, also what it doesn't set
    #[serde(default, rename = "strip", skip_serializing_if = "Vec::is_empty")]
    pub strips: Vec<Kept>,
}

/// An input or a bus in a scene. What isn't given is as at first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Kept {
    pub id: String,
    pub channels: usize,
    #[serde(skip_serializing_if = "is_default")]
    pub gain: f32,
    #[serde(skip_serializing_if = "is_default")]
    pub mute: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub solo: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub levels: BTreeMap<String, f32>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub grids: BTreeMap<String, Vec<Crossing>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub mixes: BTreeMap<String, Conversion>,
    #[serde(skip_serializing_if = "is_default")]
    pub noise: NoiseRemoval,
    #[serde(skip_serializing_if = "is_default")]
    pub gate: Gate,
    #[serde(skip_serializing_if = "is_default")]
    pub equalizer: Equalizer,
    #[serde(skip_serializing_if = "is_default")]
    pub compressor: Compressor,
    #[serde(skip_serializing_if = "is_default")]
    pub ducking: Ducking,
    #[serde(skip_serializing_if = "is_default")]
    pub limiter: Limiter,
    #[serde(skip_serializing_if = "is_default")]
    pub delay: Delay,
}

impl Kept {
    fn input(i: &Input) -> Self {
        let i = i.clone();
        Self {
            id: i.id,
            channels: i.channels,
            gain: i.gain,
            mute: i.mute,
            solo: i.solo,
            to: i.to,
            levels: i.levels,
            grids: i.grids,
            mixes: i.mixes,
            noise: i.noise,
            gate: i.gate,
            equalizer: i.equalizer,
            compressor: i.compressor,
            ducking: i.ducking,
            ..Default::default()
        }
    }
    fn bus(b: &Bus) -> Self {
        let b = b.clone();
        Self {
            id: b.id,
            channels: b.channels,
            gain: b.gain,
            mute: b.mute,
            to: b.to,
            levels: b.levels,
            grids: b.grids,
            mixes: b.mixes,
            noise: b.noise,
            equalizer: b.equalizer,
            compressor: b.compressor,
            ducking: b.ducking,
            limiter: b.limiter,
            delay: b.delay,
            ..Default::default()
        }
    }
}

/// Where a strip goes, in its setup
struct Ways<'a> {
    channels: usize,
    to: &'a mut Vec<String>,
    levels: &'a mut BTreeMap<String, f32>,
    grids: &'a mut BTreeMap<String, Vec<Crossing>>,
    mixes: &'a mut BTreeMap<String, Conversion>,
}

impl Ways<'_> {
    /// `buses` are those that are there now, with their channels in the scene, or none if they came later.
    fn set(self, kept: &Kept, buses: &[(String, usize, Option<usize>)]) {
        fn take<T: Clone>(from: &BTreeMap<String, T>, to: &mut BTreeMap<String, T>, id: &String) {
            match from.get(id) {
                Some(value) => drop(to.insert(id.clone(), value.clone())),
                None => drop(to.remove(id)),
            }
        }
        let before = std::mem::take(self.to);
        for (id, now, then) in buses {
            let on = if then.is_some() { &kept.to } else { &before };
            if on.contains(id) {
                self.to.push(id.clone());
            }
            if then.is_some() {
                take(&kept.levels, self.levels, id);
            }
            // made for other channels, they mean something else
            if *then == Some(*now) && kept.channels == self.channels {
                take(&kept.grids, self.grids, id);
                take(&kept.mixes, self.mixes, id);
            }
        }
    }
}

impl Scene {
    /// What the setup is like now. It sets all of it.
    pub fn of(id: String, name: String, config: &Config) -> Self {
        let mut scene =
            Self { id, name, levels: true, routes: true, effects: true, fade: 0.0, chosen: false, strips: vec![] };
        scene.keep(config);
        scene
    }
    pub(crate) fn keep(&mut self, config: &Config) {
        self.strips = config.inputs.iter().map(Kept::input).chain(config.buses.iter().map(Kept::bus)).collect();
    }

    /// Changes the setup to what it sets. Strips that weren't there then stay as they are.
    pub fn put(&self, config: &mut Config) {
        let kept: BTreeMap<&str, &Kept> = self.strips.iter().map(|k| (k.id.as_str(), k)).collect();
        let then = |id: &String| kept.get(id.as_str()).map(|k| k.channels);
        let buses: Vec<_> = config.buses.iter().map(|b| (b.id.clone(), b.channels, then(&b.id))).collect();
        let inputs: Vec<_> = config.inputs.iter().map(|i| i.id.clone()).collect();
        // what came later is listened to as it is now
        let ducking = |kept: &Ducking, now: &Ducking| {
            let listens = |id: &&String| (if then(id).is_some() { kept } else { now }).listens_to.contains(id);
            let acts = |acts_on: &Vec<String>| {
                let on = |(id, _, then): &&(String, usize, Option<usize>)| match (then, &now.acts_on) {
                    (None, Some(now)) => now.contains(id),
                    _ => acts_on.contains(id),
                };
                buses.iter().filter(on).map(|(id, ..)| id.clone()).collect()
            };
            Ducking {
                listens_to: inputs.iter().filter(listens).cloned().collect(),
                acts_on: kept.acts_on.as_ref().map(acts),
                ..kept.clone()
            }
        };
        macro_rules! set {
            ($strip:ident, $kept:ident, $($effect:ident)*) => {{
                if self.levels {
                    ($strip.gain, $strip.mute) = ($kept.gain, $kept.mute);
                }
                if self.routes {
                    let channels = $strip.channels;
                    let (to, levels) = (&mut $strip.to, &mut $strip.levels);
                    let (grids, mixes) = (&mut $strip.grids, &mut $strip.mixes);
                    Ways { channels, to, levels, grids, mixes }.set($kept, &buses);
                }
                if self.effects {
                    $strip.ducking = ducking(&$kept.ducking, &$strip.ducking);
                    $($strip.$effect = $kept.$effect.clone();)*
                }
            }};
        }
        for input in &mut config.inputs {
            let Some(kept) = kept.get(input.id.as_str()) else { continue };
            set!(input, kept, noise gate equalizer compressor);
            if self.levels {
                input.solo = kept.solo;
            }
        }
        for bus in &mut config.buses {
            let Some(kept) = kept.get(bus.id.as_str()) else { continue };
            set!(bus, kept, noise equalizer compressor limiter);
            if self.effects {
                let same = kept.channels == bus.channels;
                let channels = if same { kept.delay.channels.clone() } else { bus.delay.channels.clone() };
                bus.delay = Delay { channels, ..kept.delay.clone() };
            }
        }
    }

    pub(crate) fn check(&self) -> Result<()> {
        check_name(&self.name)?;
        if !(0.0..=3600.0).contains(&self.fade) {
            return Err(format!("{}: a fade can take 0 to 3600 seconds", self.name));
        }
        Ok(())
    }
}

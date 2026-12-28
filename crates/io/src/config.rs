use crate::{Compressor, Equalizer, Gate, Result, old};
use busmix_engine::{BUSES, INPUTS, SOURCES};
use busmix_plugin_link::Kind;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Where audio comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum From {
    /// A device's ID or name, or `default`
    Device(String),
    /// An application's ID
    App(String),
    /// The input is a virtual output with its name: what applications play to that
    Output,
    /// A test tone of this frequency
    Tone(f32),
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub from: From,
    /// For an application: keep playing it directly too
    #[serde(default, skip_serializing_if = "is_default")]
    pub direct: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub gain: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub mute: bool,
}

impl Source {
    pub fn new(from: From) -> Self {
        Self { from, direct: false, gain: 0.0, mute: false }
    }
}

/// The most a strip can have
pub(crate) const PLUGINS: usize = 32;

fn yes() -> bool {
    true
}

/// A plugin that a strip's sound goes through.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plugin {
    pub kind: Kind,
    /// Its maker's ID for it, the same on every computer
    pub id: String,
    /// To show it where it isn't installed
    pub name: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub maker: String,
    #[serde(default = "yes")]
    pub on: bool,
    /// Its settings, which only it understands
    #[serde(default, skip_serializing_if = "is_default")]
    pub state: String,
}

impl Plugin {
    /// One with its usual settings
    pub fn new(plugin: &busmix_plugin_link::Plugin) -> Self {
        let (id, name, maker) = (plugin.id.clone(), plugin.name.clone(), plugin.maker.clone());
        Self { kind: plugin.kind, id, name, maker, on: true, state: String::new() }
    }
    pub(crate) fn check(&self) -> Result<()> {
        let text = |t: &str| t.len() <= 256 && !t.chars().any(char::is_control);
        if self.id.is_empty() || ![&self.id, &self.name, &self.maker].into_iter().all(|t| text(t)) {
            return Err(format!("{:?} can't be a plugin's ID or name", self.id));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// Never changes. A virtual output is known to applications by it.
    pub id: String,
    /// What controllers know it by: input1, input2. It keeps it until it's removed. 0 if it has none yet.
    #[serde(default, skip_serializing_if = "is_default")]
    pub number: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub gain: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub mute: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub solo: bool,
    /// The IDs of the buses it goes to
    #[serde(default)]
    pub to: Vec<String>,
    /// How loud it is in them, in dB up to 0, by their IDs. Also remembered for others.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub levels: BTreeMap<String, f32>,
    /// Its effects, in the order the sound goes through them
    #[serde(default, skip_serializing_if = "is_default")]
    pub gate: Gate,
    #[serde(default, skip_serializing_if = "is_default")]
    pub equalizer: Equalizer,
    #[serde(default, skip_serializing_if = "is_default")]
    pub compressor: Compressor,
    #[serde(default, rename = "plugin", skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<Plugin>,
    /// All mixed together
    #[serde(default, rename = "source", skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<Source>,
}

impl Input {
    /// One without sources that goes nowhere yet
    pub fn new(id: String, name: String) -> Self {
        Self {
            id,
            number: 0,
            name,
            gain: 0.0,
            mute: false,
            solo: false,
            to: vec![],
            levels: BTreeMap::new(),
            gate: Gate::default(),
            equalizer: Equalizer::default(),
            compressor: Compressor::default(),
            plugins: vec![],
            sources: vec![],
        }
    }
}

/// A bus is physical if it has a device, and virtual otherwise.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bus {
    /// Never changes. A virtual microphone is known to applications by it.
    pub id: String,
    /// What controllers know it by: physical1, virtual1. Each kind has its own.
    #[serde(default, skip_serializing_if = "is_default")]
    pub number: u32,
    pub name: String,
    /// What it plays to: a device's ID or name, or `default`
    #[serde(default, skip_serializing_if = "is_default")]
    pub device: Option<String>,
    /// Whether applications see a virtual bus as a microphone with its name
    #[serde(default, skip_serializing_if = "is_default")]
    pub microphone: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub gain: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub mute: bool,
    /// The IDs of the buses it goes to
    #[serde(default, skip_serializing_if = "is_default")]
    pub to: Vec<String>,
    /// How loud it is in them, in dB up to 0, by their IDs. Also remembered for others.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub levels: BTreeMap<String, f32>,
    /// What its sound goes through, before the fader
    #[serde(default, rename = "plugin", skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<Plugin>,
}

/// How the mixer runs.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Sound {
    /// What the engine mixes at, and the rate of the virtual devices. Real ones keep their own.
    pub rate: u32,
    /// Frames of that rate in each block. Devices that can't have that many take the nearest they can.
    pub buffer: u32,
}

impl Default for Sound {
    fn default() -> Self {
        Self { rate: 48_000, buffer: 480 }
    }
}

impl Sound {
    pub const RATES: [u32; 3] = [44_100, 48_000, 96_000];
    pub const BUFFERS: [u32; 4] = [128, 256, 480, 1024];

    pub fn check(self) -> Result<()> {
        if !Self::RATES.contains(&self.rate) {
            return Err(format!("the sample rate can be {:?}, not {}", Self::RATES, self.rate));
        }
        let buffers = 32..=2048;
        if buffers.contains(&self.buffer) { Ok(()) } else { Err(format!("the buffer can have {buffers:?} samples")) }
    }
    /// The size of a block that's as long at another rate
    pub fn frames_at(self, rate: u32) -> u32 {
        (self.buffer as f64 * rate as f64 / self.rate as f64).round() as u32
    }
}

/// A mixer setup, as in the configuration file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, skip_serializing_if = "is_default")]
    pub sound: Sound,
    #[serde(default, rename = "input", skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<Input>,
    /// The first one with a connected device is the clock for all others
    #[serde(default, rename = "bus", skip_serializing_if = "Vec::is_empty")]
    pub buses: Vec<Bus>,
}

/// An ID nothing had before: an application set to a removed device mustn't end up with another one.
pub fn new_id() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!("{:012x}", RandomState::new().hash_one(0) >> 16)
}

/// The lowest that isn't used
pub(crate) fn free_number(used: impl Iterator<Item = u32> + Clone) -> u32 {
    (1..).find(|n| used.clone().all(|u| u != *n)).unwrap_or_default()
}

pub(crate) fn check_name(name: &str) -> Result<()> {
    let fits = !name.trim().is_empty() && name.chars().count() <= 64 && !name.chars().any(char::is_control);
    if fits { Ok(()) } else { Err(format!("{name:?} can't be a name: use 1 to 64 characters")) }
}

impl Config {
    /// Also takes files from before buses had names.
    pub fn parse(text: &str) -> Result<Self> {
        let config = match old::parse(text)? {
            Some(config) => config,
            None => toml::from_str(text).map_err(|e| e.to_string())?,
        };
        config.check()?;
        Ok(config.numbered())
    }

    /// Gives a number to strips without one, and to those with one that's there already.
    pub(crate) fn numbered(mut self) -> Self {
        fn number<'a>(all: impl Iterator<Item = &'a mut u32>) {
            let (mut used, mut without) = (vec![], vec![]);
            for number in all {
                if *number > 0 && !used.contains(number) { used.push(*number) } else { without.push(number) }
            }
            for number in without {
                *number = free_number(used.iter().copied());
                used.push(*number);
            }
        }
        number(self.inputs.iter_mut().map(|i| &mut i.number));
        for physical in [true, false] {
            let buses = self.buses.iter_mut().filter(|b| b.device.is_some() == physical);
            number(buses.map(|b| &mut b.number));
        }
        self
    }

    pub fn check(&self) -> Result<()> {
        self.sound.check()?;
        let sources: usize = self.inputs.iter().map(|i| i.sources.len()).sum();
        for (n, most, what) in
            [(self.inputs.len(), INPUTS, "inputs"), (self.buses.len(), BUSES, "buses"), (sources, SOURCES, "sources")]
        {
            if n > most {
                return Err(format!("{n} {what}: there can be {most}"));
            }
        }
        let mut ids = HashSet::new();
        let inputs = self.inputs.iter().map(|i| (&i.id, &i.name));
        for (id, name) in inputs.chain(self.buses.iter().map(|b| (&b.id, &b.name))) {
            check_name(name)?;
            let known = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
            if id.is_empty() || id.len() > 64 || !id.chars().all(known) {
                return Err(format!("{id:?} can't be an ID: use letters, digits, - and _"));
            }
            if !ids.insert(id) {
                return Err(format!("the ID {id} is there twice"));
            }
        }
        for plugins in self.inputs.iter().map(|i| &i.plugins).chain(self.buses.iter().map(|b| &b.plugins)) {
            if plugins.len() > PLUGINS {
                return Err(format!("{} plugins: there can be {PLUGINS} on a strip", plugins.len()));
            }
            plugins.iter().try_for_each(Plugin::check)?;
        }
        let places: HashMap<&str, usize> = self.buses.iter().enumerate().map(|(i, b)| (b.id.as_str(), i)).collect();
        let place = |id: &String| places.get(id.as_str()).copied().ok_or(format!("there is no bus with the ID {id}"));
        for input in &self.inputs {
            input.to.iter().chain(input.levels.keys()).try_for_each(|id| place(id).map(drop))?;
            if input.sources.iter().filter(|s| s.from == From::Output).count() > 1 {
                return Err(format!("{} is a virtual output twice", input.name));
            }
            for source in &input.sources {
                match source.from {
                    From::Tone(hz) if !(1.0..20_000.0).contains(&hz) => return Err(format!("a tone of {hz} Hz")),
                    _ => {}
                }
            }
        }
        let mut to = vec![];
        for bus in &self.buses {
            if bus.microphone && bus.device.is_some() {
                return Err(format!("{} can't have a device and be a microphone", bus.name));
            }
            bus.levels.keys().try_for_each(|id| place(id).map(drop))?;
            to.push(bus.to.iter().map(place).collect::<Result<Vec<_>>>()?);
        }
        // take away buses that go nowhere (any more) until nothing changes: what's left goes round
        let mut left: HashSet<usize> = (0..to.len()).collect();
        while let Some(end) = left.iter().copied().find(|b| to[*b].iter().all(|t| !left.contains(t))) {
            left.remove(&end);
        }
        if let Some(b) = left.iter().min() {
            return Err(format!("{} comes back to itself through other buses", self.buses[*b].name));
        }
        if self.cables().count() > BUSES {
            return Err(format!("there can be {BUSES} virtual devices"));
        }
        Ok(())
    }

    /// The IDs of the devices applications see.
    fn cables(&self) -> impl Iterator<Item = &str> {
        let outputs = self.inputs.iter().filter(|i| i.sources.iter().any(|s| s.from == From::Output));
        let microphones = self.buses.iter().filter(|b| b.microphone);
        outputs.map(|i| i.id.as_str()).chain(microphones.map(|b| b.id.as_str()))
    }
}

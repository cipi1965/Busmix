use crate::{PHYSICAL, Result, VIRTUAL};
use busmix_engine::{BUSES, INPUTS};
use serde::{Deserialize, Serialize};

/// Where an input's audio comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// A device's ID or name, or `default`
    Device(String),
    /// An application's ID
    App(String),
    /// What applications play to our virtual output, 1 to 3
    Virtual(usize),
    /// A test tone of this frequency
    Tone(f32),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// Its place in the mixer, 1 to 8, if that isn't the one after the previous input's
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip: Option<usize>,
    pub source: Source,
    /// For an application: keep playing it directly too
    #[serde(default)]
    pub unmuted: bool,
    #[serde(default)]
    pub gain: f32,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub solo: bool,
    /// The buses it goes to, e.g. `["A1", "B1"]`
    #[serde(default)]
    pub to: Vec<String>,
}

/// What a physical bus, A1 to A5, plays to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub bus: String,
    /// A device's ID or name, or `default`
    pub device: String,
    #[serde(default)]
    pub gain: f32,
    #[serde(default)]
    pub mute: bool,
}

/// A virtual microphone, B1 to B3.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Virtual {
    pub bus: String,
    #[serde(default)]
    pub gain: f32,
    #[serde(default)]
    pub mute: bool,
}

/// A mixer setup, as in the configuration file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Up to 8
    #[serde(default, rename = "input")]
    pub inputs: Vec<Input>,
    /// The first one connected is the clock for all others
    #[serde(default, rename = "output")]
    pub outputs: Vec<Output>,
    #[serde(default, rename = "microphone")]
    pub microphones: Vec<Virtual>,
}

pub fn bus_name(index: usize) -> String {
    if index < PHYSICAL { format!("A{}", index + 1) } else { format!("B{}", index - PHYSICAL + 1) }
}

pub fn bus_index(name: &str) -> Result<usize> {
    (0..BUSES)
        .find(|i| bus_name(*i).eq_ignore_ascii_case(name))
        .ok_or(format!("there is no bus {name:?}: they are A1 to A{PHYSICAL} and B1 to B{VIRTUAL}"))
}

impl Config {
    /// The inputs with their places, counted from 0. These can be too high or taken twice until `check`.
    pub fn strips(&self) -> impl Iterator<Item = (usize, &Input)> {
        let mut next = 0;
        self.inputs.iter().map(move |input| {
            let place = input.strip.map_or(next, |s| s.wrapping_sub(1));
            next = place.wrapping_add(1);
            (place, input)
        })
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        config.check()?;
        Ok(config)
    }

    pub fn check(&self) -> Result<()> {
        if self.inputs.len() > INPUTS {
            return Err(format!("{} inputs: there can be {INPUTS}", self.inputs.len()));
        }
        let mut strips = [false; INPUTS];
        for (i, _) in self.strips() {
            let strip = strips.get_mut(i).ok_or(format!("there is no such strip: they are 1 to {INPUTS}"))?;
            if std::mem::replace(strip, true) {
                return Err(format!("strip {} is there twice", i + 1));
            }
        }
        let mut used = [false; BUSES];
        let outputs = self.outputs.iter().map(|o| (&o.bus, false));
        for (name, microphone) in outputs.chain(self.microphones.iter().map(|m| (&m.bus, true))) {
            let bus = bus_index(name)?;
            if (bus >= PHYSICAL) != microphone {
                return Err(format!("{name}: outputs are A1 to A{PHYSICAL}, microphones B1 to B{VIRTUAL}"));
            }
            if std::mem::replace(&mut used[bus], true) {
                return Err(format!("{name} is there twice"));
            }
        }
        let mut cables = [false; VIRTUAL];
        for input in &self.inputs {
            input.to.iter().try_for_each(|name| bus_index(name).map(drop))?;
            match input.source {
                Source::Virtual(n) => {
                    let cable = n.checked_sub(1).and_then(|n| cables.get_mut(n));
                    let cable = cable.ok_or(format!("there is no virtual output {n}: they are 1 to {VIRTUAL}"))?;
                    if std::mem::replace(cable, true) {
                        return Err(format!("virtual output {n} is there twice"));
                    }
                }
                Source::Tone(hz) if !(1.0..20_000.0).contains(&hz) => return Err(format!("a tone of {hz} Hz")),
                _ => {}
            }
        }
        Ok(())
    }
}

//! Files from the first version: eight numbered strips with one source each, outputs A1 to A5, microphones B1 to B3.

use crate::config::{Bus, Config, From, Input, Source};
use crate::{Result, platform};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum OldSource {
    Device(String),
    App(String),
    Virtual(usize),
    Tone(f32),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldInput {
    /// Its place, which only shows in the order now
    #[serde(default)]
    strip: Option<usize>,
    source: OldSource,
    #[serde(default)]
    unmuted: bool,
    #[serde(default)]
    gain: f32,
    #[serde(default)]
    mute: bool,
    #[serde(default)]
    solo: bool,
    #[serde(default)]
    to: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldBus {
    bus: String,
    device: Option<String>,
    #[serde(default)]
    gain: f32,
    #[serde(default)]
    mute: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Old {
    #[serde(default)]
    input: Vec<OldInput>,
    #[serde(default)]
    output: Vec<OldBus>,
    #[serde(default)]
    microphone: Vec<OldBus>,
}

/// None if it isn't an old file.
pub fn parse(text: &str) -> Result<Option<Config>> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let inputs = table.get("input").and_then(|i| i.as_array());
    let old_input = inputs.is_some_and(|i| i.iter().any(|i| i.get("source").is_some_and(|s| s.is_table())));
    if table.contains_key("bus") || !(old_input || table.contains_key("output") || table.contains_key("microphone")) {
        return Ok(None);
    }
    let old: Old = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut config = Config::default();
    let bus = |name: &str| Bus {
        number: 0,
        // the IDs the virtual devices had then, so that applications keep them
        id: name.to_lowercase(),
        name: name.to_uppercase(),
        device: None,
        microphone: false,
        gain: 0.0,
        mute: false,
        to: vec![],
        levels: Default::default(),
        plugins: vec![],
    };
    for o in old.output {
        let device = o.device.ok_or(format!("{} has no device", o.bus))?;
        config.buses.push(Bus { device: Some(device), gain: o.gain, mute: o.mute, ..bus(&o.bus) });
    }
    for m in old.microphone {
        let name = format!("Busmix {}", m.bus.to_uppercase());
        config.buses.push(Bus { name, microphone: true, gain: m.gain, mute: m.mute, ..bus(&m.bus) });
    }
    let mut inputs: Vec<(usize, OldInput)> = vec![];
    for input in old.input {
        let next = inputs.last().map_or(1, |(place, _)| place + 1);
        inputs.push((input.strip.unwrap_or(next), input));
    }
    inputs.sort_by_key(|(place, _)| *place);
    for (n, (_, old)) in inputs.into_iter().enumerate() {
        let (mut id, mut direct) = (format!("strip{}", n + 1), false);
        let (from, name) = match old.source {
            OldSource::Device(d) if d == "default" => (From::Device(d), "Microphone".into()),
            OldSource::Device(d) => (From::Device(d.clone()), d),
            OldSource::App(app) => {
                direct = old.unmuted;
                (From::App(app.clone()), platform::app_name(&app))
            }
            OldSource::Virtual(n) => {
                id = format!("in{n}");
                (From::Output, format!("Busmix In {n}"))
            }
            OldSource::Tone(hz) => (From::Tone(hz), format!("{hz} Hz tone")),
        };
        let mut to: Vec<String> = old.to.iter().map(|t| t.to_lowercase()).collect();
        // sending to a bus without a device or microphone was allowed, and did nothing
        to.retain(|id| config.buses.iter().any(|b| b.id == *id));
        // some IDs are long, and names may not be
        let name = name.chars().take(64).collect();
        let (gain, mute, solo) = (old.gain, old.mute, old.solo);
        let sources = vec![Source { direct, ..Source::new(from) }];
        config.inputs.push(Input { gain, mute, solo, to, sources, ..Input::new(id, name) });
    }
    Ok(Some(config))
}

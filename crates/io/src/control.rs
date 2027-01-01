//! What keys and MIDI devices do to the mixer.

use crate::midi::{Heard, Message, Midi, Signal};
use crate::plugins::Strip;
use crate::session::{Layout, Session};
use crate::{Result, Scene};
use busmix_engine::{Controls, Level};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;

/// How much louder or quieter a press makes it, in dB
const STEP: f32 = 2.0;
/// How near a knob has to be to take hold of a level, as a part of its path
const NEAR: f32 = 0.05;

/// Where a level is on a fader that goes up to `most`, 0 to 1. Most of the path is for the levels used most.
pub fn fader_position(db: f32, most: f32) -> f32 {
    let x = ((db - Level::MIN_DB) / (most - Level::MIN_DB)).clamp(0.0, 1.0);
    x.powf(1.6)
}
pub fn fader_decibels(position: f32, most: f32) -> f32 {
    Level::MIN_DB + position.clamp(0.0, 1.0).powf(1.0 / 1.6) * (most - Level::MIN_DB)
}

/// What a key or something on a MIDI device does. Strips and scenes are given by their IDs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Does {
    Mute(String),
    /// Not muted while it's held
    Heard(String),
    /// Muted while it's held
    Silent(String),
    Solo(String),
    /// Follows a knob or a fader
    Level(String),
    Louder(String),
    Quieter(String),
    /// From a strip to a bus
    Send(String, String),
    Record(String),
    Scene(String),
    NextScene,
}

impl Does {
    pub(crate) fn ids(&self) -> Vec<&str> {
        match self {
            Does::Send(from, to) => vec![from, to],
            Does::Mute(id)
            | Does::Heard(id)
            | Does::Silent(id)
            | Does::Solo(id)
            | Does::Level(id)
            | Does::Louder(id)
            | Does::Quieter(id)
            | Does::Record(id)
            | Does::Scene(id) => vec![id],
            Does::NextScene => vec![],
        }
    }
    pub(crate) fn is_about(&self, id: &str) -> bool {
        self.ids().contains(&id)
    }
    /// For people
    pub fn text(&self, layout: &Layout) -> String {
        let name = |id: &str| {
            let inputs = layout.inputs.iter().map(|i| (&i.id, &i.name));
            let mut all = inputs.chain(layout.buses.iter().map(|b| (&b.id, &b.name)));
            let scenes = layout.scenes.iter().find(|s| s.id == id).map(|s| s.name.clone());
            all.find(|(i, _)| *i == id).map(|(_, n)| n.clone()).or(scenes).unwrap_or_default()
        };
        match self {
            Does::Mute(id) => format!("Mute {}", name(id)),
            Does::Heard(id) => format!("{} is heard while held", name(id)),
            Does::Silent(id) => format!("{} is silent while held", name(id)),
            Does::Solo(id) => format!("Solo {}", name(id)),
            Does::Level(id) => format!("Level of {}", name(id)),
            Does::Louder(id) => format!("{} louder", name(id)),
            Does::Quieter(id) => format!("{} quieter", name(id)),
            Does::Send(from, to) => format!("{} goes to {}", name(from), name(to)),
            Does::Record(id) => format!("Record {}", name(id)),
            Does::Scene(id) => format!("Scene {}", name(id)),
            Does::NextScene => "Next scene".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    #[serde(rename = "do")]
    pub does: Does,
    /// A key that works in every application, such as `ctrl-alt-m`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi: Option<Midi>,
}

impl Control {
    pub(crate) fn check(&self) -> Result<()> {
        if self.key.as_ref().is_some_and(|k| k.is_empty() || k.len() > 64) {
            return Err("a key needs a name, such as ctrl-alt-m".into());
        }
        self.midi.iter().try_for_each(Midi::check)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MidiSettings {
    /// The names of the devices that are told what changes
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sends_back: Vec<String>,
}

/// The strip with an ID
fn strip(layout: &Layout, id: &str) -> Option<Strip> {
    let input = layout.inputs.iter().find(|i| i.id == id).map(|i| Strip::Input(i.index));
    input.or_else(|| layout.buses.iter().find(|b| b.id == id).map(|b| Strip::Bus(b.index)))
}
fn level<'a>(layout: &Layout, controls: &'a Controls, id: &str) -> Option<&'a Level> {
    Some(match strip(layout, id)? {
        Strip::Input(i) => &controls.inputs[i].level,
        Strip::Bus(b) => &controls.buses[b].level,
    })
}
fn routed(controls: &Controls, from: Strip, to: usize) -> bool {
    match from {
        Strip::Input(i) => controls.inputs[i].routed(to),
        Strip::Bus(b) => controls.buses[b].routed(to),
    }
}

impl Session {
    /// Does what a key or a button is for, when it's pressed and when it's let go.
    pub fn press(&self, does: &Does, down: bool) -> Result<()> {
        let (layout, controls) = (self.layout(), self.controls());
        let held = match does {
            Does::Heard(id) => Some((id, !down)),
            Does::Silent(id) => Some((id, down)),
            _ => None,
        };
        if let Some((id, mute)) = held {
            level(&layout, controls, id).ok_or("the strip is gone")?.mute.store(mute, Relaxed);
            return Ok(());
        }
        if !down {
            return Ok(());
        }
        match does {
            Does::Mute(id) => {
                level(&layout, controls, id).ok_or("the strip is gone")?.mute.fetch_xor(true, Relaxed);
            }
            Does::Solo(id) => {
                if let Some(Strip::Input(i)) = strip(&layout, id) {
                    controls.inputs[i].solo.fetch_xor(true, Relaxed);
                }
            }
            Does::Louder(id) | Does::Quieter(id) => {
                let level = level(&layout, controls, id).ok_or("the strip is gone")?;
                level.set_db(level.db() + if matches!(does, Does::Louder(_)) { STEP } else { -STEP });
            }
            Does::Send(from, to) => {
                let (from, to) = (strip(&layout, from), strip(&layout, to));
                let (Some(from), Some(Strip::Bus(to))) = (from, to) else { return Err("the strip is gone".into()) };
                let on = !routed(controls, from, to);
                match from {
                    Strip::Input(i) => controls.inputs[i].route(to, on),
                    Strip::Bus(b) if !controls.send_bus(b, to, on) => {
                        return Err("that bus comes back to this one".into());
                    }
                    Strip::Bus(_) => {}
                }
            }
            Does::Record(id) => {
                if let Some(Strip::Bus(b)) = strip(&layout, id) {
                    self.record(b, !self.recorder(b).recording)?;
                }
            }
            Does::Scene(id) => self.choose_scene(id)?,
            Does::NextScene => self.next_scene()?,
            Does::Level(_) | Does::Heard(_) | Does::Silent(_) => {}
        }
        Ok(())
    }

    /// What a control shows on its device, 0 to 1
    fn shows(&self, does: &Does, layout: &Layout) -> Option<f32> {
        let controls = self.controls();
        let on = match does {
            Does::Mute(id) | Does::Silent(id) => level(layout, controls, id)?.mute.load(Relaxed),
            Does::Heard(id) => !level(layout, controls, id)?.mute.load(Relaxed),
            Does::Solo(id) => match strip(layout, id)? {
                Strip::Input(i) => controls.inputs[i].solo.load(Relaxed),
                Strip::Bus(_) => return None,
            },
            Does::Level(id) => {
                let level = level(layout, controls, id)?;
                return Some(fader_position(level.db(), level.most()));
            }
            Does::Send(from, to) => match strip(layout, to)? {
                Strip::Bus(to) => routed(controls, strip(layout, from)?, to),
                Strip::Input(_) => return None,
            },
            Does::Record(id) => match strip(layout, id)? {
                Strip::Bus(b) => self.recorder(b).recording,
                Strip::Input(_) => return None,
            },
            Does::Scene(id) => layout.scenes.iter().find(|s: &&std::sync::Arc<Scene>| s.id == *id)?.chosen,
            Does::Louder(_) | Does::Quieter(_) | Does::NextScene => return None,
        };
        Some(if on { 1.0 } else { 0.0 })
    }
}

/// How a knob or a fader of a device and a level are to each other
#[derive(Default)]
struct Grip {
    /// Where the knob was the last time, 0 to 1
    at: Option<f32>,
    /// What it set the level to, in dB. If that's another one now, something else has moved it.
    set: Option<f32>,
}

/// What MIDI devices said and were told
#[derive(Default)]
pub(crate) struct Hands {
    grips: HashMap<String, Grip>,
    pressed: HashMap<Midi, bool>,
    told: HashMap<Midi, u16>,
}

impl Hands {
    /// Does what something on a device is for.
    pub fn heard(&mut self, Heard { midi, value }: &Heard, session: &Session) {
        let layout = session.layout();
        let mine = layout.controls.iter().filter(|c| c.midi.as_ref() == Some(midi));
        let part = f32::from(*value) / f32::from(midi.signal.most());
        let down = part >= 0.5 || matches!(midi.signal, Signal::Note(_)) && *value > 0;
        // a knob that's turned says more than once that it's past the middle
        let before = self.pressed.insert(midi.clone(), down).unwrap_or(false);
        let once = matches!(midi.signal, Signal::Program(_));
        for control in mine {
            if let Does::Level(id) = &control.does {
                self.told.insert(midi.clone(), *value);
                self.turn(id, part, &layout, session);
            } else if once || down != before {
                // its light may have changed by itself
                self.told.remove(midi);
                // there's nobody to tell if it doesn't work
                let _ = session.press(&control.does, down);
            }
        }
        if once {
            self.pressed.remove(midi);
        }
    }
    /// A level follows only once the knob is where it is, so that it doesn't jump.
    fn turn(&mut self, id: &str, to: f32, layout: &Layout, session: &Session) {
        let Some(level) = level(layout, session.controls(), id) else { return };
        let grip = self.grips.entry(id.to_owned()).or_default();
        let now = fader_position(level.db(), level.most());
        let holds = grip.set.is_some_and(|set| (set - level.db()).abs() < 0.05);
        let passes = grip.at.is_some_and(|at| (at.min(to)..=at.max(to)).contains(&now));
        if holds || passes || (to - now).abs() <= NEAR {
            level.set_db(fader_decibels(to, level.most()));
            grip.set = Some(level.db());
        } else {
            grip.set = None;
        }
        grip.at = Some(to);
    }
    /// What devices have to be told since the last time
    pub fn news(&mut self, session: &Session) -> Vec<(String, Message)> {
        let layout = session.layout();
        let mut news = vec![];
        for control in &layout.controls {
            let Some(midi) = control.midi.as_ref().filter(|m| layout.midi.sends_back.contains(&m.device)) else {
                continue;
            };
            let Some(part) = session.shows(&control.does, &layout) else { continue };
            let value = (part * f32::from(midi.signal.most())).round() as u16;
            if self.told.get(midi) != Some(&value)
                && let Some(message) = midi.message(value)
            {
                self.told.insert(midi.clone(), value);
                news.push((midi.device.clone(), message));
            }
        }
        news
    }
    /// A device that has just come knows nothing yet.
    pub fn forget(&mut self, device: &str) {
        self.told.retain(|m, _| m.device != device);
        self.pressed.retain(|m, _| m.device != device);
    }
}

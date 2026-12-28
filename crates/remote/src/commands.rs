//! What controllers can do. A command is checked as a whole first: either all of it happens, or none.

use crate::state::{bus_id, input_id, plugin_ids, source_id};
use busmix_io::engine::{Controls, Level, Routes};
use busmix_io::{Layout, Result, Session};
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What to set: an input or a bus, or something of it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Set {
    pub input: Option<String>,
    pub bus: Option<String>,
    /// One of an input's sources
    pub source: Option<String>,
    /// The bus it goes to
    pub send: Option<String>,
    pub effect: Option<Effect>,
    pub plugin: Option<String>,

    /// In dB
    pub level: Option<f32>,
    /// Louder, or quieter, by this many dB
    pub by: Option<f32>,
    /// Seconds to get there
    pub fade: Option<f32>,
    pub mute: Option<Switch>,
    pub solo: Option<Switch>,
    pub on: Option<Switch>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Gate,
    Equalizer,
    Compressor,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Switch {
    To(bool),
    Other(Toggle),
}
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Toggle {
    Toggle,
}

impl Switch {
    fn from(self, now: bool) -> bool {
        match self {
            Switch::To(on) => on,
            Switch::Other(Toggle::Toggle) => !now,
        }
    }
    fn set(self, switch: &AtomicBool) {
        match self {
            Switch::To(on) => switch.store(on, Relaxed),
            Switch::Other(Toggle::Toggle) => {
                switch.fetch_xor(true, Relaxed);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    Input(usize),
    Bus(usize),
}

impl Side {
    fn level(self, controls: &Controls) -> &Level {
        match self {
            Side::Input(i) => &controls.inputs[i].level,
            Side::Bus(b) => &controls.buses[b].level,
        }
    }
    fn routes(self, controls: &Controls) -> &Routes {
        match self {
            Side::Input(i) => &controls.inputs[i].routes,
            Side::Bus(b) => &controls.buses[b].routes,
        }
    }
    fn routed(self, controls: &Controls, to: usize) -> bool {
        match self {
            Side::Input(i) => controls.inputs[i].routed(to),
            Side::Bus(b) => controls.buses[b].routed(to),
        }
    }
}

/// Where that is in [`Controls`] now
#[derive(Clone, Copy, Debug, PartialEq)]
enum Spot {
    Strip(Side),
    Source(usize),
    Send(Side, usize),
    Effect(usize, Effect),
    /// By key
    Plugin(u64, bool),
}

impl Spot {
    fn db(self, controls: &Controls) -> Option<f32> {
        match self {
            Spot::Strip(side) => Some(side.level(controls).db()),
            Spot::Source(s) => Some(controls.sources[s].db()),
            Spot::Send(side, to) => Some(side.routes(controls).db(to)),
            Spot::Effect(..) | Spot::Plugin(..) => None,
        }
    }
    fn set_db(self, controls: &Controls, db: f32) {
        match self {
            Spot::Strip(side) => side.level(controls).set_db(db),
            Spot::Source(s) => controls.sources[s].set_db(db),
            Spot::Send(side, to) => side.routes(controls).set_db(to, db),
            Spot::Effect(..) | Spot::Plugin(..) => {}
        }
    }
    /// The IDs in the setup of the strips it's of, which nothing else gets
    fn strips(self, layout: &Layout) -> Vec<String> {
        let input = |i| layout.input(i).map(|i| i.id.clone());
        let bus = |b| layout.bus(b).map(|b| b.id.clone());
        let side = |side| match side {
            Side::Input(i) => input(i),
            Side::Bus(b) => bus(b),
        };
        let of = match self {
            Spot::Strip(strip) => [side(strip), None],
            Spot::Send(from, to) => [side(from), bus(to)],
            Spot::Source(s) => {
                let input = layout.inputs.iter().find(|i| i.sources.iter().any(|o| o.index == s));
                [input.map(|i| i.id.clone()), None]
            }
            Spot::Effect(..) | Spot::Plugin(..) => [None, None],
        };
        of.into_iter().flatten().collect()
    }
    fn loudest(self) -> f32 {
        if matches!(self, Spot::Send(..)) { 0.0 } else { Level::MAX_DB }
    }
}

fn find(set: &Set, layout: &Layout) -> Result<Spot> {
    let bus = |id: &str| {
        let bus = layout.buses.iter().find(|b| bus_id(b) == id);
        bus.ok_or_else(|| format!("there is no bus with the ID {id}"))
    };
    let (side, sources, plugins) = match (&set.input, &set.bus) {
        (Some(id), None) => {
            let input = layout.inputs.iter().find(|i| input_id(i) == *id);
            let input = input.ok_or_else(|| format!("there is no input with the ID {id}"))?;
            (Side::Input(input.index), &*input.sources, &*input.plugins)
        }
        (None, Some(id)) => {
            let bus = bus(id)?;
            (Side::Bus(bus.index), &[][..], &*bus.plugins)
        }
        _ => return Err("say which input or bus, one of them".into()),
    };
    match (&set.source, &set.send, set.effect, &set.plugin) {
        (None, None, None, None) => Ok(Spot::Strip(side)),
        (Some(id), None, None, None) => {
            let source = sources.iter().find(|s| source_id(&s.from) == *id);
            source.map(|s| Spot::Source(s.index)).ok_or_else(|| format!("there is no source {id} in it"))
        }
        (None, Some(id), None, None) => match bus(id)?.index {
            to if side == Side::Bus(to) => Err("a bus can't go to itself".into()),
            to => Ok(Spot::Send(side, to)),
        },
        (None, None, Some(effect), None) => match side {
            Side::Input(i) => Ok(Spot::Effect(i, effect)),
            Side::Bus(_) => Err("only inputs have effects".into()),
        },
        (None, None, None, Some(id)) => {
            let place = plugin_ids(plugins).iter().position(|p| p == id);
            let place = place.ok_or_else(|| format!("there is no plugin {id} on it"))?;
            Ok(Spot::Plugin(plugins[place].key, plugins[place].on))
        }
        _ => Err("only one of source, send, effect and plugin".into()),
    }
}

/// A level on its way
struct Fade {
    /// To see that it's still there, as places and the IDs of controllers are used again
    what: Set,
    strips: Vec<String>,
    spot: Spot,
    from: f32,
    to: f32,
    start: Instant,
    time: Duration,
    /// What it was set to the last time
    last: f32,
}

#[derive(Default)]
pub struct Fades(Mutex<Vec<Fade>>);

impl Fades {
    fn lock(&self) -> MutexGuard<'_, Vec<Fade>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }
    /// Moves all levels on. One that something else has moved is left where it is.
    pub fn step(&self, session: &Session) {
        let mut fades = self.lock();
        if fades.is_empty() {
            return;
        }
        let (layout, controls) = (session.layout(), session.controls());
        fades.retain_mut(|f| {
            let here = find(&f.what, &layout) == Ok(f.spot) && f.spot.strips(&layout) == f.strips;
            if !here || f.spot.db(controls).is_none_or(|now| (now - f.last).abs() > 0.02) {
                return false;
            }
            let part = (f.start.elapsed().as_secs_f32() / f.time.as_secs_f32()).min(1.0);
            f.spot.set_db(controls, f.from + (f.to - f.from) * part);
            f.last = f.spot.db(controls).unwrap_or(f.to);
            part < 1.0
        });
    }
}

pub fn set(set: &Set, session: &Session, fades: &Fades) -> Result<()> {
    let (layout, controls) = (session.layout(), session.controls());
    let spot = find(set, &layout)?;
    let has_level = !matches!(spot, Spot::Effect(..) | Spot::Plugin(..));
    let allowed = |given: bool, can: bool, what: &str| {
        if given && !can { Err(format!("this has no {what}")) } else { Ok(()) }
    };
    allowed(set.level.is_some() || set.by.is_some(), has_level, "level")?;
    allowed(set.mute.is_some(), matches!(spot, Spot::Strip(_) | Spot::Source(_)), "mute")?;
    allowed(set.solo.is_some(), matches!(spot, Spot::Strip(Side::Input(_))), "solo")?;
    allowed(set.on.is_some(), !matches!(spot, Spot::Strip(_) | Spot::Source(_)), "on")?;
    if set.level.is_some() && set.by.is_some() {
        return Err("either level or by".into());
    }
    if set.fade.is_some() && set.level.is_none() && set.by.is_none() {
        return Err("a fade needs a level".into());
    }
    if [set.level, set.by, set.fade].into_iter().flatten().any(|n| !n.is_finite()) {
        return Err("that number is too large".into());
    }
    if set.fade.is_some_and(|s| !(0.0..=3600.0).contains(&s)) {
        return Err("a fade can take 0 to 3600 seconds".into());
    }
    if [set.level, set.by, set.fade].iter().all(Option::is_none)
        && [set.mute, set.solo, set.on].iter().all(Option::is_none)
    {
        return Err("say what to set: level, by, mute, solo or on".into());
    }

    // held until the end, so that toggles and loops are looked at by one controller at a time
    let mut fades = fades.lock();
    if let (Spot::Send(side, to), Some(on)) = (spot, set.on) {
        let on = on.from(side.routed(controls, to));
        match side {
            Side::Input(i) => controls.inputs[i].route(to, on),
            Side::Bus(b) => {
                if !controls.send_bus(b, to, on) {
                    return Err("that bus comes back to this one".into());
                }
            }
        }
    }
    if let Some(now) = spot.db(controls)
        && (set.level.is_some() || set.by.is_some())
    {
        // steps during a fade count from where it's going
        let going = fades.iter().position(|f| f.spot == spot).map(|f| fades.swap_remove(f));
        let base = going.filter(|f| (now - f.last).abs() <= 0.02).map_or(now, |f| f.to);
        let to = set.level.unwrap_or(base + set.by.unwrap_or(0.0)).clamp(Level::MIN_DB, spot.loudest());
        match set.fade {
            Some(seconds) if seconds > 0.0 => {
                let time = Duration::from_secs_f32(seconds);
                fades.push(Fade {
                    what: set.clone(),
                    strips: spot.strips(&layout),
                    spot,
                    from: now,
                    to,
                    start: Instant::now(),
                    time,
                    last: now,
                });
            }
            _ => spot.set_db(controls, to),
        }
    }
    match spot {
        Spot::Strip(side) => {
            set.mute.iter().for_each(|m| m.set(&side.level(controls).mute));
            if let (Side::Input(i), Some(solo)) = (side, set.solo) {
                solo.set(&controls.inputs[i].solo);
            }
        }
        Spot::Source(s) => set.mute.iter().for_each(|m| m.set(&controls.sources[s].mute)),
        Spot::Effect(i, effect) => {
            let effects = &controls.inputs[i].effects;
            let switch = match effect {
                Effect::Gate => &effects.gate.on,
                Effect::Equalizer => &effects.equalizer.on,
                Effect::Compressor => &effects.compressor.on,
            };
            set.on.iter().for_each(|on| on.set(switch));
        }
        Spot::Plugin(key, now) => set.on.iter().for_each(|on| session.set_plugin_on(key, on.from(now))),
        Spot::Send(..) => {}
    }
    Ok(())
}

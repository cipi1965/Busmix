//! What controllers can do. A command is checked as a whole first: either all of it happens, or none.

use crate::state::{bus_id, input_id, plugin_ids, source_id};
use busmix_io::engine::{Cell, Controls, Lag, Level, Param};
use busmix_io::{Layout, Measure, Result, Session, Strip as Side};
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
    /// With that: a channel of the strip and one of the bus, both counted from 1
    pub crossing: Option<[usize; 2]>,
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
    /// Starts a new file of a recorder, or ends it
    pub record: Option<Switch>,
    /// How much later a bus plays, in milliseconds, with the effect `delay`
    pub ms: Option<f32>,
    /// With that: more for one of its channels, counted from 1
    pub channel: Option<usize>,
    /// Measures how loud a strip's whole programme is, from nothing, or ends that
    pub measure: Option<Switch>,
    /// How loud it should be, in LUFS. 0 is no target.
    pub target: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Noise,
    Gate,
    Equalizer,
    Compressor,
    Ducking,
    Limiter,
    /// Of a bus, after all others
    Delay,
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

fn level_of(side: Side, controls: &Controls) -> &Level {
    match side {
        Side::Input(i) => &controls.inputs[i].level,
        Side::Bus(b) => &controls.buses[b].level,
    }
}
fn routed(side: Side, controls: &Controls, to: usize) -> bool {
    match side {
        Side::Input(i) => controls.inputs[i].routed(to),
        Side::Bus(b) => controls.buses[b].routed(to),
    }
}

/// Where that is in [`Controls`] now
#[derive(Clone, Copy, Debug, PartialEq)]
enum Spot {
    Strip(Side),
    Source(usize),
    Send(Side, usize),
    /// Both channels counted from 0
    Crossing(Side, usize, (usize, usize)),
    Effect(Side, Effect),
    /// By key
    Plugin(u64, bool),
}

impl Spot {
    fn db(self, layout: &Layout, controls: &Controls) -> Option<f32> {
        match self {
            Spot::Strip(side) => Some(level_of(side, controls).db()),
            Spot::Source(s) => Some(controls.sources[s].db()),
            Spot::Send(side, to) => Some(side.routes(controls).db(to)),
            Spot::Crossing(side, to, at) => Some(layout.grid(controls, side, to).cell(at.0, at.1).db),
            Spot::Effect(..) | Spot::Plugin(..) => None,
        }
    }
    fn set_db(self, layout: &Layout, controls: &Controls, db: f32) {
        match self {
            Spot::Strip(side) => level_of(side, controls).set_db(db),
            Spot::Source(s) => controls.sources[s].set_db(db),
            Spot::Send(side, to) => side.routes(controls).set_db(to, db),
            Spot::Crossing(side, to, at) => {
                let now = layout.grid(controls, side, to).cell(at.0, at.1);
                layout.set_cell(controls, side, to, at, Cell { db, ..now });
            }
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
            Spot::Send(from, to) | Spot::Crossing(from, to, _) => [side(from), bus(to)],
            Spot::Source(s) => {
                let input = layout.inputs.iter().find(|i| i.sources.iter().any(|o| o.index == s));
                [input.map(|i| i.id.clone()), None]
            }
            Spot::Effect(..) | Spot::Plugin(..) => [None, None],
        };
        of.into_iter().flatten().collect()
    }
    fn loudest(self, controls: &Controls) -> f32 {
        match self {
            Spot::Strip(side) => level_of(side, controls).most(),
            Spot::Send(..) | Spot::Crossing(..) => 0.0,
            _ => Level::MAX_DB,
        }
    }
}

fn find(set: &Set, layout: &Layout, controls: &Controls) -> Result<Spot> {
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
    if set.crossing.is_some() && set.send.is_none() {
        return Err("a crossing needs a send".into());
    }
    match (&set.source, &set.send, set.effect, &set.plugin) {
        (None, None, None, None) => Ok(Spot::Strip(side)),
        (Some(id), None, None, None) => {
            let source = sources.iter().find(|s| source_id(&s.from) == *id);
            source.map(|s| Spot::Source(s.index)).ok_or_else(|| format!("there is no source {id} in it"))
        }
        (None, Some(id), None, None) => match bus(id)?.index {
            to if side == Side::Bus(to) => Err("a bus can't go to itself".into()),
            to => match set.crossing {
                None => Ok(Spot::Send(side, to)),
                Some([i, j]) => {
                    let widths = (layout.channels(side), layout.channels(Side::Bus(to)));
                    if side.routes(controls).mix(to).is_up() {
                        // each speaker has a level, whatever it's made of
                        if i != j || !(1..=widths.1).contains(&i) {
                            return Err(format!("its speakers have levels from 1, 1 to {0}, {0}", widths.1));
                        }
                        return Ok(Spot::Crossing(side, to, (i - 1, j - 1)));
                    }
                    if !(1..=widths.0).contains(&i) || !(1..=widths.1).contains(&j) {
                        return Err(format!(
                            "these have {} and {} channels, so there's no crossing {i}, {j}",
                            widths.0, widths.1
                        ));
                    }
                    Ok(Spot::Crossing(side, to, (i - 1, j - 1)))
                }
            },
        },
        (None, None, Some(effect), None) => match (side, effect) {
            (Side::Bus(_), Effect::Gate) => Err("only inputs have a gate".into()),
            (Side::Input(_), Effect::Limiter) => Err("only buses have a limiter".into()),
            (Side::Input(_), Effect::Delay) => Err("only buses have a delay".into()),
            _ => Ok(Spot::Effect(side, effect)),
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
            let here = find(&f.what, &layout, controls) == Ok(f.spot) && f.spot.strips(&layout) == f.strips;
            if !here || f.spot.db(&layout, controls).is_none_or(|now| (now - f.last).abs() > 0.02) {
                return false;
            }
            let part = (f.start.elapsed().as_secs_f32() / f.time.as_secs_f32()).min(1.0);
            f.spot.set_db(&layout, controls, f.from + (f.to - f.from) * part);
            f.last = f.spot.db(&layout, controls).unwrap_or(f.to);
            part < 1.0
        });
    }
}

/// Sets the mixer as a scene has it: the one with this ID or name, or the next one without.
pub fn scene(wanted: Option<&str>, session: &Session) -> Result<()> {
    let Some(wanted) = wanted else { return session.next_scene() };
    let scenes = session.layout().scenes;
    let scene = scenes.iter().find(|s| s.id == wanted).or_else(|| scenes.iter().find(|s| s.name == wanted));
    session.choose_scene(&scene.ok_or_else(|| format!("there is no scene {wanted}"))?.id)
}

pub fn set(set: &Set, session: &Session, fades: &Fades) -> Result<()> {
    let (layout, controls) = (session.layout(), session.controls());
    let spot = find(set, &layout, controls)?;
    let has_level = !matches!(spot, Spot::Effect(..) | Spot::Plugin(..));
    let allowed = |given: bool, can: bool, what: &str| {
        if given && !can { Err(format!("this has no {what}")) } else { Ok(()) }
    };
    allowed(set.level.is_some() || set.by.is_some(), has_level, "level")?;
    allowed(set.mute.is_some(), matches!(spot, Spot::Strip(_) | Spot::Source(_)), "mute")?;
    allowed(set.solo.is_some(), matches!(spot, Spot::Strip(Side::Input(_))), "solo")?;
    allowed(set.on.is_some(), !matches!(spot, Spot::Strip(_) | Spot::Source(_)), "on")?;
    let recorder = match spot {
        Spot::Strip(Side::Bus(b)) => Some(b).filter(|b| layout.bus(*b).is_some_and(|b| b.recorder.is_some())),
        _ => None,
    };
    allowed(set.record.is_some(), recorder.is_some(), "recorder")?;
    let strip = match spot {
        Spot::Strip(side) => Some(side),
        _ => None,
    };
    allowed(set.measure.is_some() || set.target.is_some(), strip.is_some(), "loudness")?;
    if set.target.is_some_and(|t| t != 0.0 && !(-60.0..0.0).contains(&t)) {
        return Err("a target can be -60 to -1 LUFS, or 0 for none".into());
    }
    let delay = match spot {
        Spot::Effect(Side::Bus(b), Effect::Delay) => Some(b),
        _ => None,
    };
    allowed(set.ms.is_some() || set.channel.is_some(), delay.is_some(), "delay")?;
    if set.channel.is_some() && set.ms.is_none() {
        return Err("a channel needs ms".into());
    }
    let later: Option<(&Param, f32)> = match (delay, set.ms) {
        (Some(bus), Some(ms)) => {
            let (lag, channels) = (&controls.buses[bus].lag, layout.channels(Side::Bus(bus)));
            let (param, most) = match set.channel {
                None => (&lag.all, Lag::MOST),
                Some(n) if (1..=channels).contains(&n) => (&lag.channels[n - 1], Lag::MOST_MORE),
                Some(n) => return Err(format!("it has {channels} channels, so there's no {n}")),
            };
            if !(0.0..=most).contains(&ms) {
                return Err(format!("that delay can be 0 to {most} ms"));
            }
            Some((param, ms))
        }
        _ => None,
    };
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
    if [set.level, set.by, set.fade, set.ms, set.target].iter().all(Option::is_none)
        && [set.mute, set.solo, set.on, set.record, set.measure].iter().all(Option::is_none)
    {
        return Err("say what to set: level, by, mute, solo, on, record, ms, measure or target".into());
    }

    // held until the end, so that toggles and loops are looked at by one controller at a time
    let mut fades = fades.lock();
    if let (Some(bus), Some(record)) = (recorder, set.record) {
        // comes first, as the disk may not want it
        session.record(bus, record.from(session.recorder(bus).recording))?;
    }
    if let Some((param, ms)) = later {
        param.set(ms);
    }
    if let Some(strip) = strip {
        if let Some(target) = set.target {
            strip.loudness(controls).set_target(Some(target));
        }
        if let Some(measure) = set.measure {
            let on = measure.from(session.is_measured(strip));
            session.measure(strip, if on { Measure::Start } else { Measure::Stop });
        }
    }
    if let (Spot::Send(side, to), Some(on)) = (spot, set.on) {
        let on = on.from(routed(side, controls, to));
        match side {
            Side::Input(i) => controls.inputs[i].route(to, on),
            Side::Bus(b) => {
                if !controls.send_bus(b, to, on) {
                    return Err("that bus comes back to this one".into());
                }
            }
        }
    }
    if let (Spot::Crossing(side, to, at), Some(on)) = (spot, set.on) {
        let now = layout.grid(controls, side, to).cell(at.0, at.1);
        layout.set_cell(controls, side, to, at, Cell { on: on.from(now.on), ..now });
    }
    if let Some(now) = spot.db(&layout, controls)
        && (set.level.is_some() || set.by.is_some())
    {
        // steps during a fade count from where it's going
        let going = fades.iter().position(|f| f.spot == spot).map(|f| fades.swap_remove(f));
        let base = going.filter(|f| (now - f.last).abs() <= 0.02).map_or(now, |f| f.to);
        let to = set.level.unwrap_or(base + set.by.unwrap_or(0.0)).clamp(Level::MIN_DB, spot.loudest(controls));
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
            _ => spot.set_db(&layout, controls, to),
        }
    }
    match spot {
        Spot::Strip(side) => {
            set.mute.iter().for_each(|m| m.set(&level_of(side, controls).mute));
            if let (Side::Input(i), Some(solo)) = (side, set.solo) {
                solo.set(&controls.inputs[i].solo);
            }
        }
        Spot::Source(s) => set.mute.iter().for_each(|m| m.set(&controls.sources[s].mute)),
        Spot::Effect(Side::Bus(bus), Effect::Delay) => {
            let now = controls.buses[bus].lag.on.load(Relaxed);
            set.on.iter().for_each(|on| session.set_delayed(bus, on.from(now)));
        }
        Spot::Effect(side, effect) => {
            let effects = side.effects(controls);
            let switch = match effect {
                Effect::Noise => &effects.noise.on,
                Effect::Gate => &effects.gate.on,
                Effect::Equalizer => &effects.equalizer.on,
                Effect::Compressor => &effects.compressor.on,
                Effect::Ducking => &effects.ducking.on,
                Effect::Limiter => &effects.limiter.on,
                // inputs have none
                Effect::Delay => return Ok(()),
            };
            set.on.iter().for_each(|on| on.set(switch));
        }
        Spot::Plugin(key, now) => set.on.iter().for_each(|on| session.set_plugin_on(key, on.from(now))),
        Spot::Send(..) | Spot::Crossing(..) => {}
    }
    Ok(())
}

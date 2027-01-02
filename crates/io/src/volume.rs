//! A bus's fader that also is the volume of its device: 0 dB is as loud as the device goes, and only what's above that,
//! or below what it can do, is left to the engine. It works both ways, so the volume keys move the fader.

use crate::platform::Dial;
use crate::session::{Goes, Shared, lock};
use busmix_engine::{BUSES, Level};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// What a device's volume is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Volume {
    /// Below the loudest
    pub db: f32,
    /// As the system shows it
    pub percent: u32,
    /// None if it can't be muted
    pub muted: Option<bool>,
}

/// The volume of a device, by the system. Tests have their own.
pub(crate) trait Turns {
    /// The quietest it can be, below the loudest
    fn floor(&self) -> f32;
    /// None if the device is gone
    fn read(&self) -> Option<Volume>;
    fn set(&self, db: f32);
    fn mute(&self, muted: bool);
}

/// Why a device can't be turned, for people
pub(crate) const NONE: &str = "It has none";

/// How often it's looked at
pub(crate) const OFTEN: Duration = Duration::from_millis(40);
const SELDOM: Duration = Duration::from_millis(200);
/// When to look for a device again that can't be turned
pub(crate) const AGAIN: Duration = Duration::from_secs(2);
/// Devices take a moment, and have steps: what they show so soon after a change of ours is no one else's
const OURS: Duration = Duration::from_millis(500);
/// Smaller changes are none
const SAME: f32 = 0.05;
/// By how much a device is turned to see if it does, in dB, and how long it has for that
const TRIAL: f32 = 3.0;
const TRIED: Duration = Duration::from_millis(300);

fn fader(volume: f32, floor: f32) -> f32 {
    if volume <= floor + SAME { Level::MIN_DB } else { volume.clamp(Level::MIN_DB, 0.0) }
}

pub(crate) struct Follow<D> {
    dial: D,
    /// The device only shows a volume, and the engine does all of it
    shown: bool,
    floor: f32,
    /// What the fader and the device were when they agreed
    fader: f32,
    device: f32,
    muted: bool,
    changed: Option<Instant>,
}

impl<D: Turns> Follow<D> {
    /// The device keeps its volume, and the fader what's above it.
    pub fn new(dial: D, level: &Level) -> Option<Self> {
        let (now, floor) = (dial.read()?, dial.floor());
        let boost = level.db().max(0.0);
        level.set_device(Some(now.db));
        level.set_db(if now.db < -SAME { fader(now.db, floor) } else { boost });
        now.muted.iter().for_each(|m| level.mute.store(*m, Relaxed));
        let muted = level.mute.load(Relaxed);
        Some(Self { dial, shown: false, floor, fader: level.db(), device: now.db, muted, changed: None })
    }

    /// For one of ours, which only shows a volume: it gets the fader's.
    pub fn show(dial: D, level: &Level, now: Instant) -> Option<Self> {
        let (floor, fader, muted) = (dial.floor(), level.db(), level.mute.load(Relaxed));
        dial.set(fader.clamp(floor, 0.0));
        dial.mute(muted);
        let device = dial.read()?.db;
        Some(Self { dial, shown: true, floor, fader, device, muted, changed: Some(now) })
    }

    /// The device's volume in percent. None if it's gone.
    pub fn step(&mut self, level: &Level, now: Instant) -> Option<u32> {
        let device = |fader: f32| fader.clamp(self.floor, 0.0);
        let wanted = level.db();
        let turn = (wanted != self.fader && device(wanted) != device(self.fader)).then(|| device(wanted));
        self.fader = wanted;
        let muted = level.mute.load(Relaxed);
        let mute = (muted != self.muted).then_some(muted);
        self.muted = muted;
        turn.iter().for_each(|db| self.dial.set(*db));
        mute.iter().for_each(|m| self.dial.mute(*m));
        if turn.is_some() || mute.is_some() {
            self.changed = Some(now);
        }
        let found = self.dial.read()?;
        if !self.shown {
            level.set_device(Some(found.db));
        }
        if self.changed.is_none_or(|c| now.duration_since(c) > OURS) {
            if (found.db - self.device).abs() > SAME {
                level.set_db(fader(found.db, self.floor));
                self.fader = level.db();
            }
            if let Some(muted) = found.muted.filter(|m| *m != self.muted) {
                level.mute.store(muted, Relaxed);
                self.muted = muted;
            }
        }
        self.device = found.db;
        Some(found.percent)
    }
}

/// Whether a device really turns: some drivers, like NDI's on the Mac, say they have a volume and take any, but stay as
/// they are. It's a little quieter for a moment. None if it's gone.
pub(crate) fn turns(dial: &impl Turns) -> Option<bool> {
    let first = dial.read()?.db;
    // more than the steps of most
    let other = if first - TRIAL > dial.floor() { first - TRIAL } else { first + TRIAL };
    dial.set(other);
    let start = Instant::now();
    let moved = loop {
        if (dial.read()?.db - first).abs() > SAME {
            break true;
        }
        if start.elapsed() > TRIED {
            break false;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    dial.set(first);
    Some(moved)
}

/// Joins both, so that nothing gets louder or quieter. None if the device is gone.
pub(crate) fn join(dial: &impl Turns, level: &Level) -> Option<()> {
    let now = dial.read()?;
    // a closed fader stays closed
    let both = if level.db() <= Level::MIN_DB { Level::MIN_DB } else { level.db() + now.db };
    level.set_db(both);
    let muted = level.mute.load(Relaxed) || now.muted == Some(true);
    level.mute.store(muted, Relaxed);
    dial.mute(muted);
    dial.set(both.clamp(dial.floor(), 0.0));
    level.set_device(dial.read().map(|f| f.db));
    Some(())
}

/// The device keeps its volume, and the fader has only what the engine did.
pub(crate) fn part(level: &Level) {
    if level.db() > Level::MIN_DB {
        level.set_db(level.db() - level.device_db());
    }
    level.set_device(None);
}

/// Follows all faders that are joined, until the session ends.
pub(crate) fn run(shared: &Arc<Shared>) {
    struct Bus {
        id: String,
        follow: Option<Follow<Dial>>,
        tried: Instant,
    }
    let mut all: [Option<Bus>; BUSES] = std::array::from_fn(|_| None);
    while !shared.stops() {
        let mut wanted: [Option<String>; BUSES] = std::array::from_fn(|_| None);
        let joined: Vec<usize> = {
            let layout = lock(&shared.layout);
            let joined = layout.buses.iter().filter(|b| b.device_volume && matches!(b.goes, Goes::Device(_)));
            joined.map(|b| b.index).collect()
        };
        for bus in joined {
            // two would pull at it
            wanted[bus] = shared.device_of(bus).filter(|id| !wanted.iter().flatten().any(|w| w == id));
        }
        let now = Instant::now();
        for (b, id) in wanted.into_iter().enumerate() {
            let level = &shared.controls().buses[b].level;
            if all[b].as_ref().map(|a| &a.id) != id.as_ref() {
                if all[b].is_some() {
                    level.set_device(None);
                }
                all[b] = id.map(|id| Bus { id, follow: None, tried: now - AGAIN });
            }
            let Some(bus) = &mut all[b] else {
                shared.show_volume(b, None);
                continue;
            };
            if bus.follow.is_none() && now.duration_since(bus.tried) >= AGAIN {
                bus.tried = now;
                bus.follow = shared.dial(&bus.id).ok().and_then(|d| Follow::new(d, level));
            }
            let percent = bus.follow.as_mut().and_then(|f| f.step(level, now));
            if percent.is_none() && bus.follow.take().is_some() {
                level.set_device(None);
            }
            shared.show_volume(b, percent);
        }
        std::thread::sleep(if all.iter().any(Option::is_some) { OFTEN } else { SELDOM });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Steps of 2 dB, down to -40
    struct Fake {
        db: Cell<f32>,
        muted: Cell<bool>,
        stuck: bool,
    }
    fn device(db: f32) -> Fake {
        Fake { db: Cell::new(db), muted: Cell::new(false), stuck: false }
    }
    impl Turns for &Fake {
        fn floor(&self) -> f32 {
            -40.0
        }
        fn read(&self) -> Option<Volume> {
            let db = self.db.get();
            Some(Volume { db, percent: (100.0 + db * 2.5) as u32, muted: Some(self.muted.get()) })
        }
        fn set(&self, db: f32) {
            if !self.stuck {
                self.db.set((db / 2.0).round() * 2.0);
            }
        }
        fn mute(&self, muted: bool) {
            self.muted.set(muted);
        }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn joining_and_parting_change_nothing_that_is_heard() {
        let device = device(-20.0);
        let level = Level::default();
        level.set_db(12.0);
        join(&&device, &level).unwrap();
        assert!(close(level.db(), -8.0) && close(device.db.get(), -8.0));
        let mut follow = Follow::new(&device, &level).unwrap();
        assert_eq!(follow.step(&level, Instant::now()), Some(80));
        assert!(close(level.db(), -8.0) && close(level.device_db(), -8.0));
        part(&level);
        assert!(close(level.db(), 0.0) && close(device.db.get(), -8.0));
        // louder than the device goes
        device.db.set(-4.0);
        level.set_db(10.0);
        join(&&device, &level).unwrap();
        Follow::new(&device, &level).unwrap();
        assert!(close(level.db(), 6.0) && close(level.device_db(), 0.0) && device.db.get() == 0.0);
        part(&level);
        assert!(close(level.db(), 6.0));
    }

    #[test]
    fn each_moves_the_other() {
        let device = device(-10.0);
        let level = Level::default();
        let mut follow = Follow::new(&device, &level).unwrap();
        assert!(close(level.db(), -10.0));
        let mut now = Instant::now();
        let mut step = |follow: &mut Follow<&Fake>| {
            now += Duration::from_millis(600);
            follow.step(&level, now);
        };
        // its steps don't move the fader
        level.set_db(-14.9);
        (0..3).for_each(|_| step(&mut follow));
        assert!(close(level.db(), -14.9) && device.db.get() == -14.0);
        // the volume keys
        device.db.set(-6.0);
        device.muted.set(true);
        step(&mut follow);
        assert!(close(level.db(), -6.0) && level.mute.load(Relaxed));
        level.mute.store(false, Relaxed);
        step(&mut follow);
        assert!(!device.muted.get());
        // what the device can't do is left to the engine
        level.set_db(-50.0);
        (0..2).for_each(|_| step(&mut follow));
        assert!(device.db.get() == -40.0 && close(level.db(), -50.0) && close(level.device_db(), -40.0));
        level.set_db(5.0);
        (0..2).for_each(|_| step(&mut follow));
        assert!(device.db.get() == 0.0 && close(level.db(), 5.0) && close(level.device_db(), 0.0));
        // down to nothing
        device.db.set(-40.0);
        step(&mut follow);
        assert_eq!(level.db(), Level::MIN_DB);
    }

    #[test]
    fn one_of_ours_only_shows_the_volume() {
        let device = device(0.0);
        let level = Level::default();
        level.set_db(-20.0);
        level.mute.store(true, Relaxed);
        let mut now = Instant::now();
        let mut follow = Follow::show(&device, &level, now).unwrap();
        assert!(device.db.get() == -20.0 && device.muted.get() && close(level.db(), -20.0));
        let mut step = |follow: &mut Follow<&Fake>| {
            now += Duration::from_millis(600);
            follow.step(&level, now);
        };
        device.db.set(-30.0);
        device.muted.set(false);
        step(&mut follow);
        assert!(close(level.db(), -30.0) && !level.mute.load(Relaxed));
        assert!(close(level.device_db(), 0.0), "the engine does it all");
        // louder than can be shown
        level.set_db(6.0);
        (0..2).for_each(|_| step(&mut follow));
        assert!(device.db.get() == 0.0 && close(level.db(), 6.0));
    }

    #[test]
    fn a_device_that_only_says_it_turns_is_found_out() {
        for (db, stuck) in [(0.0, true), (-20.0, true), (0.0, false), (-20.0, false), (-40.0, false)] {
            let device = Fake { stuck, ..device(db) };
            assert_eq!(turns(&&device), Some(!stuck));
            assert_eq!(device.db.get(), db, "it's put back");
        }
    }
}

use crate::{BUSES, Effects, INPUTS, SOURCES};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

/// Everything a user interface sets and reads, from any thread. Inputs, buses and sources that aren't in use have a
/// place too; `reset` one before using it for something new.
pub struct Controls {
    pub inputs: Box<[Strip]>,
    pub buses: Box<[Bus]>,
    /// What's mixed together into the inputs
    pub sources: Box<[Level]>,
    /// The buses in use, a bit each
    open: AtomicU64,
}

impl Default for Controls {
    fn default() -> Self {
        fn all<T: Default>(n: usize) -> Box<[T]> {
            (0..n).map(|_| T::default()).collect()
        }
        Self { inputs: all(INPUTS), buses: all(BUSES), sources: all(SOURCES), open: AtomicU64::new(0) }
    }
}

impl Controls {
    /// Starts a bus, with nothing sent to or from it.
    pub fn open_bus(&self, bus: usize) {
        self.close_bus(bus);
        self.buses[bus].level.reset();
        self.open.fetch_or(1 << bus, Relaxed);
    }
    pub fn close_bus(&self, bus: usize) {
        self.open.fetch_and(!(1 << bus), Relaxed);
        self.buses[bus].routes.reset();
        let to = self.inputs.iter().map(|i| &i.routes).chain(self.buses.iter().map(|b| &b.routes));
        to.for_each(|r| {
            r.set(bus, false);
            r.set_db(bus, 0.0);
        });
    }
    pub fn is_open(&self, bus: usize) -> bool {
        self.open_buses() & 1 << bus != 0
    }
    pub(crate) fn open_buses(&self) -> u64 {
        self.open.load(Relaxed)
    }

    /// Whether sending `from` to `to` would bring a bus's sound back to itself.
    pub fn would_loop(&self, from: usize, to: usize) -> bool {
        let (mut reached, mut next) = (0u64, 1u64 << to);
        while next != 0 {
            let bus = next.trailing_zeros() as usize;
            reached |= 1 << bus;
            next = (next | self.buses[bus].routes.bits()) & !reached;
        }
        reached & 1 << from != 0
    }
    /// Sends a bus to another one, or stops that. Refuses to make a loop. Call it from one thread only: two sends that
    /// are fine alone can make a loop together.
    pub fn send_bus(&self, from: usize, to: usize, on: bool) -> bool {
        if on && self.would_loop(from, to) {
            return false;
        }
        self.buses[from].routes.set(to, on);
        true
    }
}

/// The buses something is sent to, and how loud. A route that's off keeps its level.
pub struct Routes {
    on: AtomicU64,
    gains: [AtomicU32; BUSES],
}

impl Default for Routes {
    fn default() -> Self {
        Self { on: AtomicU64::new(0), gains: std::array::from_fn(|_| AtomicU32::new(1f32.to_bits())) }
    }
}

impl Routes {
    /// Sets the level of the route to a bus. It's at most 0 dB: a route only makes things quieter.
    pub fn set_db(&self, bus: usize, db: f32) {
        self.gains[bus].store(gain(db, 0.0).to_bits(), Relaxed);
    }
    pub fn db(&self, bus: usize) -> f32 {
        decibels(f32::from_bits(self.gains[bus].load(Relaxed)))
    }
    /// What the sound is multiplied by on its way to a bus
    pub(crate) fn target(&self, bus: usize) -> f32 {
        if self.bits() & 1 << bus != 0 { f32::from_bits(self.gains[bus].load(Relaxed)) } else { 0.0 }
    }
    fn reset(&self) {
        self.on.store(0, Relaxed);
        (0..BUSES).for_each(|b| self.set_db(b, 0.0));
    }
    fn set(&self, bus: usize, on: bool) {
        assert!(bus < BUSES);
        if on {
            self.on.fetch_or(1 << bus, Relaxed);
        } else {
            self.on.fetch_and(!(1 << bus), Relaxed);
        }
    }
    pub(crate) fn bits(&self) -> u64 {
        self.on.load(Relaxed)
    }
}

#[derive(Default)]
pub struct Strip {
    pub level: Level,
    pub solo: AtomicBool,
    /// Before the fader
    pub effects: Effects,
    pub routes: Routes,
}

#[derive(Default)]
pub struct Bus {
    pub level: Level,
    pub routes: Routes,
}

/// The gain for a level in dB: none at the bottom of a fader.
fn gain(db: f32, most: f32) -> f32 {
    if db.is_nan() || db <= Level::MIN_DB { 0.0 } else { 10f32.powf(db.min(most) / 20.0) }
}
fn decibels(gain: f32) -> f32 {
    (20.0 * gain.log10()).max(Level::MIN_DB)
}

/// A fader with its mute button and meter.
pub struct Level {
    gain: AtomicU32,
    pub mute: AtomicBool,
    peaks: [AtomicU32; 2],
    /// The same for remote controls: taking them resets them
    remote_peaks: [AtomicU32; 2],
}

impl Default for Level {
    fn default() -> Self {
        Self {
            gain: AtomicU32::new(1f32.to_bits()),
            mute: AtomicBool::new(false),
            peaks: Default::default(),
            remote_peaks: Default::default(),
        }
    }
}

impl Level {
    /// The loudest a fader goes: +12 dB, as on Voicemeeter.
    pub const MAX_DB: f32 = 12.0;
    /// At or below this a fader is fully closed.
    pub const MIN_DB: f32 = -60.0;

    pub fn set_db(&self, db: f32) {
        self.gain.store(gain(db, Self::MAX_DB).to_bits(), Relaxed);
    }
    pub fn db(&self) -> f32 {
        decibels(f32::from_bits(self.gain.load(Relaxed)))
    }
    pub fn reset(&self) {
        self.set_db(0.0);
        self.mute.store(false, Relaxed);
        self.take_peaks();
        self.take_remote_peaks();
    }
    pub(crate) fn target(&self) -> f32 {
        if self.mute.load(Relaxed) { 0.0 } else { f32::from_bits(self.gain.load(Relaxed)) }
    }
    /// The highest left and right peaks since the last call (1.0 is full scale).
    pub fn take_peaks(&self) -> [f32; 2] {
        [0, 1].map(|c| f32::from_bits(self.peaks[c].swap(0, Relaxed)))
    }
    /// The same since the last call of this one, so that a window and remote controls don't miss what the other took
    pub fn take_remote_peaks(&self) -> [f32; 2] {
        [0, 1].map(|c| f32::from_bits(self.remote_peaks[c].swap(0, Relaxed)))
    }
    pub(crate) fn add_peaks(&self, peaks: [f32; 2]) {
        for stored in [&self.peaks, &self.remote_peaks] {
            for (stored, peak) in stored.iter().zip(peaks) {
                // the bits of non-negative floats sort like the floats
                stored.fetch_max(peak.to_bits(), Relaxed);
            }
        }
    }
}

impl Strip {
    pub fn reset(&self) {
        self.level.reset();
        self.solo.store(false, Relaxed);
        self.effects.reset();
        self.routes.reset();
    }
    pub fn route(&self, bus: usize, on: bool) {
        self.routes.set(bus, on);
    }
    pub fn routed(&self, bus: usize) -> bool {
        bus < BUSES && self.routes.bits() & 1 << bus != 0
    }
}

impl Bus {
    pub fn routed(&self, bus: usize) -> bool {
        bus < BUSES && self.routes.bits() & 1 << bus != 0
    }
}

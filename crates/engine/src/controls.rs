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
        self.buses[bus].routes.0.store(0, Relaxed);
        let to = self.inputs.iter().map(|i| &i.routes).chain(self.buses.iter().map(|b| &b.routes));
        to.for_each(|r| r.set(bus, false));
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

/// The buses something is sent to.
#[derive(Default)]
pub struct Routes(AtomicU64);

impl Routes {
    fn set(&self, bus: usize, on: bool) {
        assert!(bus < BUSES);
        if on {
            self.0.fetch_or(1 << bus, Relaxed);
        } else {
            self.0.fetch_and(!(1 << bus), Relaxed);
        }
    }
    pub(crate) fn bits(&self) -> u64 {
        self.0.load(Relaxed)
    }
}

#[derive(Default)]
pub struct Strip {
    pub level: Level,
    pub solo: AtomicBool,
    /// Before the fader
    pub effects: Effects,
    pub(crate) routes: Routes,
}

#[derive(Default)]
pub struct Bus {
    pub level: Level,
    pub(crate) routes: Routes,
}

/// A fader with its mute button and meter.
pub struct Level {
    gain: AtomicU32,
    pub mute: AtomicBool,
    peaks: [AtomicU32; 2],
}

impl Default for Level {
    fn default() -> Self {
        Self { gain: AtomicU32::new(1f32.to_bits()), mute: AtomicBool::new(false), peaks: Default::default() }
    }
}

impl Level {
    /// The loudest a fader goes: +12 dB, as on Voicemeeter.
    pub const MAX_DB: f32 = 12.0;
    /// At or below this a fader is fully closed.
    pub const MIN_DB: f32 = -60.0;

    pub fn set_db(&self, db: f32) {
        let gain = if db.is_nan() || db <= Self::MIN_DB { 0.0 } else { 10f32.powf(db.min(Self::MAX_DB) / 20.0) };
        self.gain.store(gain.to_bits(), Relaxed);
    }
    pub fn db(&self) -> f32 {
        (20.0 * f32::from_bits(self.gain.load(Relaxed)).log10()).max(Self::MIN_DB)
    }
    pub fn reset(&self) {
        self.set_db(0.0);
        self.mute.store(false, Relaxed);
        self.take_peaks();
    }
    pub(crate) fn target(&self) -> f32 {
        if self.mute.load(Relaxed) { 0.0 } else { f32::from_bits(self.gain.load(Relaxed)) }
    }
    /// The highest left and right peaks since the last call (1.0 is full scale).
    pub fn take_peaks(&self) -> [f32; 2] {
        [0, 1].map(|c| f32::from_bits(self.peaks[c].swap(0, Relaxed)))
    }
    pub(crate) fn add_peaks(&self, peaks: [f32; 2]) {
        for (stored, peak) in self.peaks.iter().zip(peaks) {
            // the bits of non-negative floats sort like the floats
            stored.fetch_max(peak.to_bits(), Relaxed);
        }
    }
}

impl Strip {
    pub fn reset(&self) {
        self.level.reset();
        self.solo.store(false, Relaxed);
        self.effects.reset();
        self.routes.0.store(0, Relaxed);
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

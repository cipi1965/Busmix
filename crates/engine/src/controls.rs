use crate::{BUSES, INPUTS};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::Relaxed};

/// Everything a user interface sets and reads, from any thread.
#[derive(Default)]
pub struct Controls {
    pub inputs: [Strip; INPUTS],
    pub buses: [Bus; BUSES],
}

pub struct Strip {
    pub level: Level,
    pub solo: AtomicBool,
    routes: AtomicU8,
}

pub struct Bus {
    pub level: Level,
}

/// A fader with its mute button and meter.
pub struct Level {
    gain: AtomicU32,
    pub mute: AtomicBool,
    peaks: [AtomicU32; 2],
}

impl Default for Level {
    fn default() -> Self {
        Self {
            gain: AtomicU32::new(1f32.to_bits()),
            mute: AtomicBool::new(false),
            peaks: Default::default(),
        }
    }
}

impl Default for Strip {
    fn default() -> Self {
        Self {
            level: Level::default(),
            solo: AtomicBool::new(false),
            routes: AtomicU8::new(0),
        }
    }
}

impl Default for Bus {
    fn default() -> Self {
        Self {
            level: Level::default(),
        }
    }
}

impl Level {
    /// The loudest a fader goes: +12 dB, as on Voicemeeter.
    pub const MAX_DB: f32 = 12.0;
    /// At or below this a fader is fully closed.
    pub const MIN_DB: f32 = -60.0;

    pub fn set_db(&self, db: f32) {
        let gain = if db.is_nan() || db <= Self::MIN_DB {
            0.0
        } else {
            10f32.powf(db.min(Self::MAX_DB) / 20.0)
        };
        self.gain.store(gain.to_bits(), Relaxed);
    }
    pub fn db(&self) -> f32 {
        (20.0 * f32::from_bits(self.gain.load(Relaxed)).log10()).max(Self::MIN_DB)
    }
    pub(crate) fn target(&self) -> f32 {
        if self.mute.load(Relaxed) {
            0.0
        } else {
            f32::from_bits(self.gain.load(Relaxed))
        }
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
    pub fn route(&self, bus: usize, on: bool) {
        assert!(bus < BUSES);
        if on {
            self.routes.fetch_or(1 << bus, Relaxed);
        } else {
            self.routes.fetch_and(!(1 << bus), Relaxed);
        }
    }
    pub fn routed(&self, bus: usize) -> bool {
        bus < BUSES && self.routes.load(Relaxed) & 1 << bus != 0
    }
}

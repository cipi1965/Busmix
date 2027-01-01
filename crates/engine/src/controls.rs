use crate::{BUSES, CHANNELS, Detour, Effects, Frame, Grid, INPUTS, Lag, Mix, Outputs, PAIRS, SOURCES, Scope, Steps};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};

/// Everything a user interface sets and reads, from any thread. Inputs, buses and sources that aren't in use have a
/// place too; `reset` one before using it for something new.
pub struct Controls {
    pub inputs: Box<[Strip]>,
    pub buses: Box<[Bus]>,
    /// What's mixed together into the inputs
    pub sources: Box<[Level]>,
    /// The sound of a strip, to draw it
    pub scope: Scope,
    /// The buses in use, a bit each
    open: AtomicU64,
}

impl Default for Controls {
    fn default() -> Self {
        fn all<T: Default>(n: usize) -> Box<[T]> {
            (0..n).map(|_| T::default()).collect()
        }
        let scope = Scope::default();
        Self { inputs: all(INPUTS), buses: all(BUSES), sources: all(SOURCES), scope, open: AtomicU64::new(0) }
    }
}

impl Controls {
    /// Starts a bus, with nothing sent to or from it.
    pub fn open_bus(&self, bus: usize) {
        self.close_bus(bus);
        self.buses[bus].level.reset();
        self.buses[bus].width.set(2);
        self.open.fetch_or(1 << bus, Relaxed);
    }
    pub fn close_bus(&self, bus: usize) {
        self.open.fetch_and(!(1 << bus), Relaxed);
        self.buses[bus].routes.reset();
        self.buses[bus].effects.reset();
        self.buses[bus].detour.reset();
        self.buses[bus].lag.reset();
        self.buses[bus].loudness.reset();
        self.buses[bus].outputs.set(None);
        self.buses[bus].outputs.set_adaptive(false);
        let to = self.inputs.iter().map(|i| &i.routes).chain(self.buses.iter().map(|b| &b.routes));
        to.for_each(|r| {
            r.set(bus, false);
            r.set_db(bus, 0.0);
            r.set_usual(bus);
        });
        self.inputs.iter().for_each(|i| {
            i.effects.ducking.only.fetch_and(!(1 << bus), Relaxed);
        });
    }
    /// Stops an input, and what listens to it.
    pub fn close_input(&self, input: usize) {
        self.inputs[input].reset();
        let all = self.inputs.iter().map(|i| &i.effects).chain(self.buses.iter().map(|b| &b.effects));
        all.for_each(|e| {
            e.ducking.listens.fetch_and(!(1 << input), Relaxed);
        });
    }
    /// How far up the faders of all inputs and buses go, in dB. Those above that come down to it.
    pub fn set_most(&self, db: f32) {
        let all = self.inputs.iter().map(|i| &i.level).chain(self.buses.iter().map(|b| &b.level));
        all.for_each(|l| l.set_most(db));
    }
    pub fn most(&self) -> f32 {
        self.inputs[0].level.most()
    }
    pub fn is_open(&self, bus: usize) -> bool {
        self.open_buses() & 1 << bus != 0
    }
    pub(crate) fn open_buses(&self) -> u64 {
        self.open.load(Relaxed)
    }

    /// A strip's way out or back is another one now: inputs come first, then buses.
    pub fn forget_delay(&self, strip: usize) {
        let detour = if strip < INPUTS { &self.inputs[strip].detour } else { &self.buses[strip - INPUTS].detour };
        detour.forget_delay();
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
    /// Those with a grid of their own, instead of the usual one
    changed: AtomicU64,
    grids: Box<[[AtomicU64; CHANNELS]]>,
    /// How the channels become others, as in [`Mix::ALL`]
    mixes: [AtomicU8; BUSES],
    /// For surround, how much of the middle the centre gets, in percent
    centres: [AtomicU8; BUSES],
}

impl Default for Routes {
    fn default() -> Self {
        Self {
            on: AtomicU64::new(0),
            gains: std::array::from_fn(|_| AtomicU32::new(1f32.to_bits())),
            changed: AtomicU64::new(0),
            grids: (0..BUSES).map(|_| Default::default()).collect(),
            mixes: std::array::from_fn(|_| AtomicU8::new(0)),
            centres: std::array::from_fn(|_| AtomicU8::new(Self::CENTRE)),
        }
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
    /// Which channels go where on the way to a bus, or `None` for the usual way.
    pub fn set_grid(&self, bus: usize, grid: Option<Grid>) {
        if let Some(grid) = grid {
            self.grids[bus].iter().zip(grid.0).for_each(|(row, new)| row.store(new, Relaxed));
            self.changed.fetch_or(1 << bus, Relaxed);
        } else {
            self.changed.fetch_and(!(1 << bus), Relaxed);
        }
    }
    /// `None` if it's the usual one
    pub fn grid(&self, bus: usize) -> Option<Grid> {
        let changed = self.changed.load(Relaxed) & 1 << bus != 0;
        changed.then(|| Grid(std::array::from_fn(|i| self.grids[bus][i].load(Relaxed))))
    }
    /// How much of the middle the centre gets at first, in percent: the voices are there, and the front stays one
    pub const CENTRE: u8 = 70;

    /// How the channels become those of a bus. It needs a [`crate::Converter`], and until that's there it's as before.
    /// The grid is another one's: what it was isn't kept.
    pub fn set_mix(&self, bus: usize, mix: Mix) {
        if self.mix(bus).is_up() || mix.is_up() {
            self.set_grid(bus, None);
        }
        self.mixes[bus].store(mix as u8, Relaxed);
    }
    pub fn mix(&self, bus: usize) -> Mix {
        Mix::ALL[self.mixes[bus].load(Relaxed) as usize]
    }
    pub fn set_centre(&self, bus: usize, percent: u8) {
        self.centres[bus].store(percent.min(100), Relaxed);
    }
    pub fn centre(&self, bus: usize) -> u8 {
        self.centres[bus].load(Relaxed)
    }
    /// The channels go to a bus as if nobody had changed that.
    pub fn set_usual(&self, bus: usize) {
        self.set_mix(bus, Mix::Plain);
        self.set_grid(bus, None);
        self.set_centre(bus, Self::CENTRE);
    }
    fn reset(&self) {
        self.on.store(0, Relaxed);
        (0..BUSES).for_each(|b| {
            self.set_db(b, 0.0);
            self.set_usual(b);
        });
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

/// How many channels a strip has: 1, 2, 4, 6 or 8. With one, both sides of its pair always have the same sound, so that
/// effects, plugins and devices need no other way for it.
pub struct Width(AtomicU8);

impl Default for Width {
    fn default() -> Self {
        Self(AtomicU8::new(2))
    }
}

impl Width {
    /// The grids to and from it should be reset, as they were made for another number.
    pub fn set(&self, channels: usize) {
        let channels = if channels == 1 { 1 } else { 2 * channels.div_ceil(2).clamp(1, PAIRS) };
        self.0.store(channels as u8, Relaxed);
    }
    pub fn channels(&self) -> usize {
        self.0.load(Relaxed) as usize
    }
    pub(crate) fn pairs(&self) -> usize {
        self.channels().div_ceil(2)
    }
}

#[derive(Default)]
pub struct Strip {
    pub width: Width,
    pub level: Level,
    pub solo: AtomicBool,
    /// Before the fader, but for ducking, which comes with it
    pub effects: Effects,
    /// After the effects
    pub detour: Detour,
    pub routes: Routes,
    /// After the fader
    pub loudness: Steps,
}

#[derive(Default)]
pub struct Bus {
    pub width: Width,
    pub level: Level,
    /// Before the fader, but for the limiter, which comes after it
    pub effects: Effects,
    /// After the effects, but for the limiter
    pub detour: Detour,
    pub routes: Routes,
    /// Which of its channels go where in its device
    pub outputs: Outputs,
    /// How much later it plays than other buses get it
    pub lag: Lag,
    /// After the limiter
    pub loudness: Steps,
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
    /// How far up it goes, in dB
    most: AtomicU32,
    pub mute: AtomicBool,
    /// What the device after it does of the gain, up to 1
    device: AtomicU32,
    peaks: [AtomicU32; CHANNELS],
    /// The same for remote controls: taking them resets them
    remote_peaks: [AtomicU32; CHANNELS],
}

impl Default for Level {
    fn default() -> Self {
        Self {
            gain: AtomicU32::new(1f32.to_bits()),
            most: AtomicU32::new(Self::MAX_DB.to_bits()),
            mute: AtomicBool::new(false),
            device: AtomicU32::new(1f32.to_bits()),
            peaks: Default::default(),
            remote_peaks: Default::default(),
        }
    }
}

impl Level {
    /// How far up a fader goes if nothing else is chosen: +12 dB, as on Voicemeeter.
    pub const MAX_DB: f32 = 12.0;
    /// At or below this a fader is fully closed.
    pub const MIN_DB: f32 = -60.0;

    pub fn set_db(&self, db: f32) {
        self.gain.store(gain(db, self.most()).to_bits(), Relaxed);
    }
    pub fn most(&self) -> f32 {
        f32::from_bits(self.most.load(Relaxed))
    }
    fn set_most(&self, db: f32) {
        self.most.store(db.to_bits(), Relaxed);
        if self.db() > db {
            self.set_db(db);
        }
    }
    pub fn db(&self) -> f32 {
        decibels(f32::from_bits(self.gain.load(Relaxed)))
    }
    pub fn reset(&self) {
        self.set_db(0.0);
        self.mute.store(false, Relaxed);
        self.set_device(None);
        self.take_peaks();
        self.take_remote_peaks();
    }
    pub(crate) fn target(&self) -> f32 {
        if self.mute.load(Relaxed) {
            return 0.0;
        }
        let gain = f32::from_bits(self.gain.load(Relaxed));
        // the device may be about to follow the fader up: until then it's too quiet, and never too loud
        (gain / self.device_gain()).min(gain.max(1.0))
    }
    /// The device after it turns the sound down by this itself, in dB: only the rest of the gain is left to do. None if
    /// it's not to be counted.
    pub fn set_device(&self, db: Option<f32>) {
        let gain = db.map_or(1.0, |db| 10f32.powf(db.clamp(Self::MIN_DB, 0.0) / 20.0));
        self.device.store(gain.to_bits(), Relaxed);
    }
    pub(crate) fn device_gain(&self) -> f32 {
        f32::from_bits(self.device.load(Relaxed))
    }
    /// What the device does of it, in dB
    pub fn device_db(&self) -> f32 {
        20.0 * self.device_gain().log10()
    }
    /// The highest peaks of each channel since the last call (1.0 is full scale).
    pub fn take_peaks(&self) -> [f32; CHANNELS] {
        std::array::from_fn(|c| f32::from_bits(self.peaks[c].swap(0, Relaxed)))
    }
    /// The same since the last call of this one, so that a window and remote controls don't miss what the other took
    pub fn take_remote_peaks(&self) -> [f32; CHANNELS] {
        std::array::from_fn(|c| f32::from_bits(self.remote_peaks[c].swap(0, Relaxed)))
    }
    pub(crate) fn add_peaks(&self, pair: usize, peaks: Frame) {
        for stored in [&self.peaks, &self.remote_peaks] {
            for (stored, peak) in stored[2 * pair..].iter().zip(peaks) {
                // the bits of non-negative floats sort like the floats
                stored.fetch_max(peak.to_bits(), Relaxed);
            }
        }
    }
}

impl Strip {
    pub fn reset(&self) {
        self.width.set(2);
        self.level.reset();
        self.solo.store(false, Relaxed);
        self.effects.reset();
        self.detour.reset();
        self.routes.reset();
        self.loudness.reset();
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

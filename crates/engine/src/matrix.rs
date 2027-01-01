use crate::engine::{RAMP, bits, step};
use crate::grid::Gains;
use crate::{CHANNELS, Cell, Converter, DEVICE_PAIRS, Frame, Grid, Mix, Tap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// Channels of a device
const WIDE: usize = 2 * DEVICE_PAIRS;
const BANKS: usize = WIDE / CHANNELS;

/// How the channels of a bus (rows) go into those of a device (columns).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Matrix([Grid; BANKS]);

impl Matrix {
    /// Whether the same crossings are on, with the same levels.
    pub fn sounds_like(&self, other: &Self) -> bool {
        self.on().eq(other.on())
    }
    /// The one for a bus with so many channels that goes to these of a device, counted from 0, as [`Tap::to_device`].
    pub fn usual(bus: usize, channels: &[usize]) -> Self {
        let mut matrix = Self::default();
        let mut set = |i, j, gain: f32| matrix.set(i, j, Cell { on: true, db: 20.0 * gain.log10() });
        Tap::to_device(bus, channels).each(|from, to, sides, gain| match sides {
            None => (0..2).for_each(|side| set(2 * from + side, 2 * to + side, gain)),
            Some((a, b)) => set(2 * from + a, 2 * to + b, gain),
        });
        matrix
    }
    /// One for these of a device, counted from 0, with a grid that has a column for each
    pub fn of(grid: &Grid, channels: &[usize]) -> Self {
        let mut matrix = Self::default();
        for (j, channel) in channels.iter().enumerate().take(CHANNELS) {
            (0..CHANNELS).for_each(|i| matrix.set(i, *channel, grid.cell(i, j)));
        }
        matrix
    }
    pub fn cell(&self, from: usize, to: usize) -> Cell {
        self.0[to / CHANNELS].cell(from, to % CHANNELS)
    }
    pub fn set(&mut self, from: usize, to: usize, cell: Cell) {
        self.0[to / CHANNELS].set(from, to % CHANNELS, cell);
    }
    /// The crossings that are on
    pub fn on(&self) -> impl Iterator<Item = (usize, usize, Cell)> {
        let all = (0..CHANNELS).flat_map(move |i| (0..WIDE).map(move |j| (i, j, self.cell(i, j))));
        all.filter(|c| c.2.on)
    }
    /// The device's channels that get something, counted from 0
    pub fn channels(&self) -> Vec<usize> {
        (0..WIDE).filter(|j| (0..CHANNELS).any(|i| self.cell(i, *j).on)).collect()
    }
}

/// The matrix of a bus on the way to its device, if it isn't the usual one.
#[derive(Default)]
pub struct Outputs {
    changed: AtomicBool,
    adaptive: AtomicBool,
    banks: [[AtomicU64; CHANNELS]; BANKS],
}

impl Outputs {
    pub fn set(&self, matrix: Option<Matrix>) {
        if let Some(matrix) = matrix {
            let rows = self.banks.iter().flatten().zip(matrix.0.iter().flat_map(|g| g.0));
            rows.for_each(|(row, new)| row.store(new, Relaxed));
        }
        self.changed.store(matrix.is_some(), Relaxed);
    }
    /// `None` if it's the usual one
    pub fn get(&self) -> Option<Matrix> {
        let grid = |bank: &[AtomicU64; CHANNELS]| Grid(std::array::from_fn(|i| bank[i].load(Relaxed)));
        self.is_changed().then(|| Matrix(self.banks.each_ref().map(grid)))
    }
    /// Whether fewer channels are made as by [`crate::Mix::Adaptive`]. It needs a [`crate::Converter`].
    pub fn set_adaptive(&self, on: bool) {
        self.adaptive.store(on, Relaxed);
    }
    pub fn adaptive(&self) -> bool {
        self.adaptive.load(Relaxed)
    }
    fn is_changed(&self) -> bool {
        self.changed.load(Relaxed)
    }
}

/// What the engine does with that. The usual one has a quicker way, so this only runs while it's another, or on its way
/// from or to one.
pub(crate) struct Crossed {
    runs: bool,
    /// Something was connected, and nothing was heard there yet
    fresh: bool,
    /// While it runs
    gains: Box<Wide>,
}
type Wide = [[f32; WIDE]; CHANNELS];

/// What each channel of a device gets of those of its bus
fn targets(matrix: Option<&Matrix>, tap: &Tap, bank: &Gains) -> Wide {
    let mut all = [[0.0; WIDE]; CHANNELS];
    match matrix {
        Some(matrix) => {
            for (i, row) in all.iter_mut().enumerate() {
                let bytes = matrix.0.iter().flat_map(|grid| (0..CHANNELS).map(move |j| grid.byte(i, j)));
                row.iter_mut().zip(bytes).for_each(|(gain, byte)| *gain = bank.of(byte));
            }
        }
        None => tap.each(|from, to, sides, gain| match sides {
            None => (0..2).for_each(|side| all[2 * from + side][2 * to + side] = gain),
            Some((a, b)) => all[2 * from + a][2 * to + b] = gain,
        }),
    }
    all
}

/// What [`Folded`] did
pub(crate) enum Fold {
    /// Nothing: the usual way is to do it
    Usual,
    /// The same, with what's in `wide` now, as the bus isn't to be heard fully
    Fading,
    /// All of it, with these pairs of the device, a bit each
    Done(u32),
}

/// Makes fewer channels of a bus for its device with a [`Converter`], or lets the usual way do it. From one to the other
/// it's silent for a moment.
pub(crate) struct Folded {
    /// The device's channels it's made for, a bit each, or none for the usual way
    now: u64,
    gain: f32,
}

impl Folded {
    pub fn new() -> Self {
        Self { now: 0, gain: 1.0 }
    }

    /// Adds the bus to what goes to its device, unless the usual way is to do that.
    #[allow(clippy::too_many_arguments)]
    pub fn run(
        &mut self,
        outputs: &Outputs,
        (tap, bank, smoothing): (&Tap, &Gains, f32),
        converter: Option<&mut Converter>,
        mix: &[Box<[Frame]>],
        wide: &mut [Box<[Frame]>],
        out: &mut [Frame],
        pairs: usize,
    ) -> Fold {
        let frames = out.len() / pairs;
        let ready = converter.is_some() && outputs.adaptive();
        if !ready && self.now == 0 && self.gain == 1.0 {
            return Fold::Usual;
        }
        let parts = targets(outputs.get().as_ref(), tap, bank);
        let heard = (0..(2 * pairs).min(WIDE)).filter(|j| parts[..2 * mix.len()].iter().any(|row| row[*j] != 0.0));
        let all = heard.fold(0u64, |all, j| all | 1 << j);
        let wanted = if ready && Mix::Adaptive.fits(2 * mix.len(), all.count_ones() as usize) { all } else { 0 };
        let mut fresh = false;
        if self.now != wanted && self.gain == 0.0 {
            (self.now, fresh) = (wanted, true);
        }
        let target = if self.now == wanted { 1.0 } else { 0.0 };
        let gain = &mut self.gain;
        let fade = |gain: &mut f32, pair: &mut [Frame]| {
            for part in pair.chunks_mut(RAMP) {
                let (first, last) = step(gain, target, smoothing);
                let slope = (last - first) / part.len() as f32;
                part.iter_mut().enumerate().for_each(|(n, f)| *f = f.map(|x| x * (first + slope * (n + 1) as f32)));
            }
        };
        let before = *gain;
        let Some(converter) = converter.filter(|_| self.now != 0) else {
            // it's gone only when nobody wanted it for a while
            self.now = 0;
            if before == 1.0 && target == 1.0 {
                return Fold::Usual;
            }
            for (from, to) in mix.iter().zip(wide.iter_mut()) {
                *gain = before;
                to[..frames].copy_from_slice(&from[..frames]);
                fade(gain, &mut to[..frames]);
            }
            return Fold::Fading;
        };
        let (from, to) = (2 * mix.len(), self.now.count_ones() as usize);
        if fresh {
            converter.start(Mix::Adaptive, from, to);
        }
        let mut some = [[0.0; CHANNELS]; CHANNELS];
        for (row, all) in some.iter_mut().zip(&parts) {
            row.iter_mut().zip(bits(self.now)).for_each(|(gain, j)| *gain = all[j]);
        }
        let made = &mut wide[..to.div_ceil(2)];
        converter.run(&some, 0.0, mix, made, frames);
        for pair in made.iter_mut() {
            *gain = before;
            fade(gain, &mut pair[..frames]);
        }
        let mut used = 0;
        for (n, j) in bits(self.now).enumerate() {
            used |= 1 << (j / 2);
            let to = out[j / 2..].iter_mut().step_by(pairs);
            to.zip(made[n / 2].iter()).for_each(|(y, x)| y[j % 2] += x[n % 2]);
        }
        Fold::Done(used)
    }
}

impl Crossed {
    pub fn new() -> Self {
        Self { runs: false, fresh: true, gains: Box::new([[0.0; WIDE]; CHANNELS]) }
    }
    /// Something else is connected.
    pub fn restart(&mut self) {
        (self.runs, self.fresh) = (false, true);
    }

    /// Adds a bus to what goes to its device, which has so many pairs, moving the gains without a click. Returns the pairs
    /// that are in use, a bit each, or nothing if the usual way does it.
    pub fn run(
        &mut self,
        outputs: &Outputs,
        (tap, bank, smoothing): (&Tap, &Gains, f32),
        mix: &[Box<[Frame]>],
        out: &mut [Frame],
        pairs: usize,
    ) -> Option<u32> {
        let fresh = std::mem::take(&mut self.fresh);
        let matrix = outputs.get();
        if !self.runs && matrix.is_none() {
            return None;
        }
        let targets = targets(matrix.as_ref(), tap, bank);
        if !self.runs {
            self.runs = true;
            *self.gains = if fresh { targets } else { self::targets(None, tap, bank) };
        }
        // what the bus or the device doesn't have isn't heard
        for (i, (row, targets)) in self.gains.iter_mut().zip(&targets).enumerate() {
            let heard = if i < 2 * mix.len() { 2 * pairs } else { 0 }.min(WIDE);
            row[heard..].copy_from_slice(&targets[heard..]);
        }
        let mut used = 0;
        for (i, row) in self.gains.iter_mut().enumerate().take(2 * mix.len()) {
            let (from, side) = (&mix[i / 2], i % 2);
            for (j, now) in row.iter_mut().enumerate().take(2 * pairs) {
                let target = targets[i][j];
                if *now == 0.0 && target == 0.0 {
                    continue;
                }
                used |= 1 << (j / 2);
                for (from, out) in from.chunks(RAMP).zip(out.chunks_mut(RAMP * pairs)) {
                    let (first, last) = step(now, target, smoothing);
                    let slope = (last - first) / (out.len() / pairs) as f32;
                    for (n, (x, y)) in from.iter().zip(out[j / 2..].iter_mut().step_by(pairs)).enumerate() {
                        y[j % 2] += x[side] * (first + slope * (n + 1) as f32);
                    }
                }
            }
        }
        // back as usual
        self.runs = matrix.is_some() || *self.gains != targets;
        Some(used)
    }
}

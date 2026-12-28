use crate::engine::{RAMP, step};
use crate::grid::Gains;
use crate::{CHANNELS, Cell, DEVICE_PAIRS, Frame, Grid, Tap};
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
        let mut targets = [[0.0; WIDE]; CHANNELS];
        let usual = |to: &mut Wide| {
            tap.each(|from, to_pair, sides, gain| match sides {
                None => (0..2).for_each(|side| to[2 * from + side][2 * to_pair + side] = gain),
                Some((a, b)) => to[2 * from + a][2 * to_pair + b] = gain,
            });
        };
        match &matrix {
            Some(matrix) => {
                for (i, row) in targets.iter_mut().enumerate() {
                    let bytes = matrix.0.iter().flat_map(|grid| (0..CHANNELS).map(move |j| grid.byte(i, j)));
                    row.iter_mut().zip(bytes).for_each(|(gain, byte)| *gain = bank.of(byte));
                }
            }
            None => usual(&mut targets),
        }
        if !self.runs {
            self.runs = true;
            *self.gains = [[0.0; WIDE]; CHANNELS];
            if fresh { *self.gains = targets } else { usual(&mut self.gains) }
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

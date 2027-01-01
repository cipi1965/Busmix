use crate::{CHANNELS, Level};

/// Where one channel of a strip meets one of a bus.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cell {
    pub on: bool,
    /// Kept while it's off. In half dB, from -60 to 0.
    pub db: f32,
}

/// How the channels of a strip (rows) go into those of a bus (columns).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid(pub(crate) [u64; CHANNELS]);

/// On, and 0 dB
const FULL: u8 = ON | STEPS;
const ON: u8 = 0x80;
const STEPS: u8 = 120;

/// The cell of a channel in a bus before anyone changes it, with these numbers of channels: each goes to the one with the
/// same number. What a bus has no channel for is mixed into others, so that nothing gets lost.
const fn usual(from: usize, to: usize, i: usize, j: usize) -> u8 {
    // half dB less than full
    const fn less(half_db: u8) -> u8 {
        ON | (STEPS - half_db)
    }
    let own = i == j;
    if to == 1 && from > 1 {
        // half of what both sides would have, so that what's in the middle stays as loud
        return match i {
            _ if j > 0 => 0,
            2 if from >= 6 => less(6),
            4.. if from >= 6 => less(18),
            _ => less(12),
        };
    }
    if i < to {
        // one channel is for both sides
        return if own || (from == 1 && j == 1) { FULL } else { 0 };
    }
    let same_side = i % 2 == j % 2;
    match (to, i) {
        (2, _) if from <= 4 => {
            if same_side {
                FULL
            } else {
                0
            }
        }
        // in films, 3 is the centre and 4 the bass
        (2, 2) => less(6),
        (2, 3) => less(12),
        (6, _) if j >= 4 && same_side => less(6),
        (6, _) => 0,
        _ if j < 2 && same_side => less(6),
        _ => 0,
    }
}

impl Default for Grid {
    /// Nothing goes anywhere
    fn default() -> Self {
        Self([STEPS as u64 * 0x0101_0101_0101_0101; CHANNELS])
    }
}

impl Grid {
    /// The one for a strip and a bus with so many channels that nobody has changed.
    pub const fn usual(from: usize, to: usize) -> Self {
        let mut grid = [STEPS as u64 * 0x0101_0101_0101_0101; CHANNELS];
        let mut i = 0;
        while i < from && i < CHANNELS {
            let mut j = 0;
            while j < to && j < CHANNELS {
                let cell = usual(from, to, i, j);
                if cell != 0 {
                    grid[i] = grid[i] & !(0xff << (8 * j)) | (cell as u64) << (8 * j);
                }
                j += 1;
            }
            i += 1;
        }
        Self(grid)
    }

    pub fn cell(&self, from: usize, to: usize) -> Cell {
        let byte = self.byte(from, to);
        Cell { on: byte & ON != 0, db: ((byte & !ON) as f32 - STEPS as f32) / 2.0 }
    }
    pub fn set(&mut self, from: usize, to: usize, cell: Cell) {
        let db = if cell.db.is_nan() { 0.0 } else { cell.db.clamp(Level::MIN_DB, 0.0) };
        let byte = (db * 2.0 + STEPS as f32).round() as u8 | if cell.on { ON } else { 0 };
        self.0[from] = self.0[from] & !(0xff << (8 * to)) | (byte as u64) << (8 * to);
    }
    pub(crate) fn byte(&self, from: usize, to: usize) -> u8 {
        (self.0[from] >> (8 * to)) as u8
    }
}

/// The gain for each byte of a grid
pub(crate) struct Gains([f32; 256]);

impl Gains {
    pub fn new() -> Self {
        Self(std::array::from_fn(|byte| match byte as u8 {
            // -60 dB is silence, as on the faders
            byte if byte & ON == 0 || byte == ON => 0.0,
            byte => 10f32.powf(((byte & !ON).min(STEPS) as f32 - STEPS as f32) / 40.0),
        }))
    }
    pub fn of(&self, byte: u8) -> f32 {
        self.0[byte as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(grid: Grid) -> Vec<(usize, usize, f32)> {
        let all = (0..CHANNELS).flat_map(|i| (0..CHANNELS).map(move |j| (i, j)));
        all.map(|(i, j)| (i, j, grid.cell(i, j))).filter(|c| c.2.on).map(|(i, j, c)| (i + 1, j + 1, c.db)).collect()
    }

    #[test]
    fn usual_grids_lose_nothing() {
        assert_eq!(on(Grid::usual(2, 2)), [(1, 1, 0.0), (2, 2, 0.0)]);
        assert_eq!(on(Grid::usual(2, 8)), [(1, 1, 0.0), (2, 2, 0.0)]);
        assert_eq!(on(Grid::usual(1, 2)), [(1, 1, 0.0), (1, 2, 0.0)]);
        assert_eq!(on(Grid::usual(4, 2)), [(1, 1, 0.0), (2, 2, 0.0), (3, 1, 0.0), (4, 2, 0.0)]);
        let film = [(1, 1, 0.0), (2, 2, 0.0), (3, 1, -3.0), (3, 2, -3.0), (4, 1, -6.0), (4, 2, -6.0)];
        assert_eq!(on(Grid::usual(6, 2)), [&film[..], &[(5, 1, -3.0), (6, 2, -3.0)]].concat());
        assert_eq!(on(Grid::usual(8, 8)).len(), 8);
        // into one
        assert_eq!(on(Grid::usual(1, 1)), [(1, 1, 0.0)]);
        assert_eq!(on(Grid::usual(2, 1)), [(1, 1, -6.0), (2, 1, -6.0)]);
        assert_eq!(on(Grid::usual(4, 1)), [1, 2, 3, 4].map(|i| (i, 1, -6.0)));
        let levels = [-6.0, -6.0, -3.0, -6.0, -9.0, -9.0];
        assert_eq!(on(Grid::usual(6, 1)), std::array::from_fn::<_, 6, _>(|i| (i + 1, 1, levels[i])));
        for from in 1..=CHANNELS {
            for to in 1..=CHANNELS {
                let all = on(Grid::usual(from, to));
                assert!((1..=from).all(|i| all.iter().any(|c| c.0 == i)), "{from} to {to}: {all:?}");
                assert!(all.iter().all(|c| c.0 <= from && c.1 <= to));
            }
        }
    }

    #[test]
    fn cells_keep_their_level_while_off() {
        let mut grid = Grid::default();
        grid.set(7, 7, Cell { on: true, db: -12.3 });
        grid.set(7, 6, Cell { on: false, db: -80.0 });
        assert_eq!(grid.cell(7, 7), Cell { on: true, db: -12.5 });
        assert_eq!(grid.cell(7, 6), Cell { on: false, db: -60.0 });
        assert_eq!(grid.cell(0, 0), Cell { on: false, db: 0.0 });
        let gains = Gains::new();
        assert_eq!((gains.of(grid.byte(7, 6)), gains.of(FULL), gains.of(ON)), (0.0, 1.0, 0.0));
        assert!((gains.of(grid.byte(7, 7)) - 0.2371).abs() < 1e-4);
    }
}

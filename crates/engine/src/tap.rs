use crate::grid::{Gains, Grid};
use crate::{CHANNELS, Frame};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Step {
    #[default]
    None,
    /// A pair to a pair, counted in pairs
    Pair(u8, u8, f32),
    /// A channel to a channel
    One(u8, u8, f32),
}

/// Which channels of a device belong to which of a strip, in one direction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tap {
    steps: [Step; 2 * CHANNELS],
    /// The pairs of the device it uses, a bit each
    pub(crate) used: u32,
}

impl Tap {
    /// From these channels of a device, counted from 0, to a strip with so many. One is for both sides. A strip with one
    /// channel gets both too, and the engine makes one of them.
    pub fn from_device(channels: &[usize], strip: usize) -> Self {
        Self::new(channels.len(), strip.max(2), |i, j| (channels[i], j), |i, _| channels[i])
    }
    /// From a strip with so many channels to these of a device. One gets both sides.
    pub fn to_device(strip: usize, channels: &[usize]) -> Self {
        Self::new(strip, channels.len(), |i, j| (i, channels[j]), |_, j| channels[j])
    }

    fn new(
        from: usize,
        to: usize,
        place: impl Fn(usize, usize) -> (usize, usize),
        device: impl Fn(usize, usize) -> usize,
    ) -> Self {
        let gains = Gains::new();
        // what goes to a single channel is what would be heard on both sides, in the middle
        let grid = Grid::usual(from, to.max(2));
        let gain = |i: usize, j: usize| match to {
            1 => (gains.of(grid.byte(i, 0)) + gains.of(grid.byte(i, 1))) / 2.0,
            _ => gains.of(grid.byte(i, j)),
        };
        let cells = (0..from.min(CHANNELS)).flat_map(|i| (0..to.min(CHANNELS)).map(move |j| (i, j)));
        let mut left: Vec<_> = cells.map(|(i, j)| (i, j, gain(i, j))).filter(|c| c.2 != 0.0).collect();
        let used = left.iter().fold(0, |used, c| used | 1 << (device(c.0, c.1) / 2));
        let mut steps = vec![];
        while let Some((i, j, gain)) = (!left.is_empty()).then(|| left.remove(0)) {
            let (a, b) = place(i, j);
            // both sides of a pair together are quicker
            let other = left.iter().position(|c| place(c.0, c.1) == (a + 1, b + 1) && c.2 == gain);
            match other.filter(|_| a % 2 == 0 && b % 2 == 0) {
                Some(other) => {
                    left.remove(other);
                    steps.push(Step::Pair(a as u8 / 2, b as u8 / 2, gain));
                }
                None => steps.push(Step::One(a as u8, b as u8, gain)),
            }
        }
        let mut all = [Step::None; 2 * CHANNELS];
        all.iter_mut().zip(steps).for_each(|(all, step)| *all = step);
        Self { steps: all, used }
    }

    /// Calls `f` for each part of it: with the pair and side it comes from, those it goes to, and the gain. Without
    /// sides, it's a whole pair.
    pub(crate) fn each(&self, mut f: impl FnMut(usize, usize, Option<(usize, usize)>, f32)) {
        for step in &self.steps {
            match *step {
                Step::None => return,
                Step::Pair(from, to, gain) => f(from as usize, to as usize, None, gain),
                Step::One(from, to, gain) => {
                    let (from, to) = (from as usize, to as usize);
                    f(from / 2, to / 2, Some((from % 2, to % 2)), gain)
                }
            }
        }
    }
}

/// Adds one side of a pair to one side of another, or both to both.
pub(crate) fn add_part<'a>(
    from: &[Frame],
    to: impl Iterator<Item = &'a mut Frame>,
    sides: Option<(usize, usize)>,
    gain: impl Fn(usize) -> f32,
) {
    let both = from.iter().zip(to).enumerate();
    match sides {
        None => both.for_each(|(i, (x, y))| {
            let g = gain(i);
            y[0] += x[0] * g;
            y[1] += x[1] * g;
        }),
        Some((a, b)) => both.for_each(|(i, (x, y))| y[b] += x[a] * gain(i)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::type_complexity)]
    fn parts(tap: Tap) -> Vec<(usize, usize, Option<(usize, usize)>, f32)> {
        let mut all = vec![];
        tap.each(|a, b, sides, gain| all.push((a, b, sides, gain)));
        all
    }

    #[test]
    fn channels_go_where_they_belong() {
        assert_eq!(parts(Tap::from_device(&[0, 1], 2)), [(0, 0, None, 1.0)]);
        assert_eq!(parts(Tap::from_device(&[2, 3], 8)), [(1, 0, None, 1.0)]);
        assert_eq!(parts(Tap::from_device(&[3], 2)), [(1, 0, Some((1, 0)), 1.0), (1, 0, Some((1, 1)), 1.0)]);
        assert_eq!(parts(Tap::from_device(&[1, 2], 2)), [(0, 0, Some((1, 0)), 1.0), (1, 0, Some((0, 1)), 1.0)]);
        assert_eq!(parts(Tap::to_device(2, &[4, 5])), [(0, 2, None, 1.0)]);
        assert_eq!(parts(Tap::to_device(2, &[5])), [(0, 2, Some((0, 1)), 0.5), (0, 2, Some((1, 1)), 0.5)]);
        assert_eq!(parts(Tap::to_device(4, &[0, 1])), [(0, 0, None, 1.0), (1, 0, None, 1.0)]);
        assert_eq!(Tap::to_device(8, &[0, 1, 2, 3, 4, 5, 6, 7]).used, 0b1111);
        assert_eq!(Tap::from_device(&[62], 2).used, 1 << 31);
        // all of a wide strip in one channel
        let film = parts(Tap::to_device(6, &[0]));
        assert_eq!(film.len(), 6);
        assert!((film[2].3 - 0.708).abs() < 1e-3 && (film[4].3 - 0.354).abs() < 1e-3);
    }
}

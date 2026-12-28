use crate::Frame;
use std::f64::consts::PI;

/// How carefully a link resamples.
#[derive(Clone, Copy, Debug)]
pub struct Quality {
    taps: usize,
    phases: usize,
}

impl Quality {
    pub const HIGH: Self = Self { taps: 48, phases: 512 };
    /// Audibly poor. For simulating long runs quickly.
    pub const DRAFT: Self = Self { taps: 4, phases: 8 };
}

/// Interpolates a stream at any position with a windowed sinc.
pub(crate) struct Resampler {
    taps: usize,
    phases: usize,
    /// `phases + 1` rows of `taps` coefficients
    table: Box<[f32]>,
    /// For each pair, the last `taps` frames, stored twice so that they're always contiguous
    history: Box<[Frame]>,
    at: usize,
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..40 {
        term *= (x / 2.0 / k as f64).powi(2);
        sum += term;
    }
    sum
}

impl Resampler {
    /// `step`: input frames per output frame.
    pub fn new(quality: Quality, step: f64, pairs: usize) -> Self {
        // going down in rate, a longer filter removes what the lower rate can't carry
        let stretch = step.max(1.0);
        let taps = ((quality.taps as f64 * stretch).ceil() as usize).next_multiple_of(4);
        let phases = quality.phases;
        let cutoff = 0.93 / stretch;
        let mut table = vec![0f32; (phases + 1) * taps];
        for (p, row) in table.chunks_exact_mut(taps).enumerate() {
            let centre = (taps / 2 - 1) as f64 + p as f64 / phases as f64;
            let raw: Vec<f64> = (0..taps)
                .map(|t| {
                    let x = t as f64 - centre;
                    let sinc = if x == 0.0 { cutoff } else { (PI * cutoff * x).sin() / (PI * x) };
                    let w = (x / (taps / 2) as f64).clamp(-1.0, 1.0);
                    sinc * bessel_i0(9.0 * (1.0 - w * w).sqrt())
                })
                .collect();
            let sum: f64 = raw.iter().sum();
            row.iter_mut().zip(raw).for_each(|(c, r)| *c = (r / sum) as f32);
        }
        Self { taps, phases, table: table.into(), history: vec![[0.0; 2]; taps * 2 * pairs].into(), at: 0 }
    }

    /// Frames between a sample going in and coming out.
    pub fn delay(&self) -> usize {
        self.taps / 2
    }

    pub fn clear(&mut self) {
        self.history.fill([0.0; 2]);
    }

    /// Takes the next frame of each pair.
    #[inline]
    pub fn push(&mut self, mut next: impl FnMut(usize) -> Frame) {
        for (pair, history) in self.history.chunks_exact_mut(2 * self.taps).enumerate() {
            let frame = next(pair);
            history[self.at] = frame;
            history[self.at + self.taps] = frame;
        }
        self.at = (self.at + 1) % self.taps;
    }

    /// A pair's signal `fraction` (0 to 1) of a frame after the middle of the history.
    #[inline]
    pub fn sample(&self, pair: usize, fraction: f64) -> Frame {
        let phase = fraction * self.phases as f64;
        let row = (phase as usize).min(self.phases - 1);
        let blend = (phase - row as f64) as f32;
        let rows = &self.table[row * self.taps..(row + 2) * self.taps];
        let (a, b) = rows.split_at(self.taps);
        let first = 2 * self.taps * pair + self.at;
        let history = &self.history[first..first + self.taps];
        // four independent sums, so the compiler can use vector instructions
        let mut sums = [[0f32; 2]; 4];
        for ((h, a), b) in
            history.as_chunks::<4>().0.iter().zip(a.as_chunks::<4>().0.iter()).zip(b.as_chunks::<4>().0.iter())
        {
            for i in 0..4 {
                let c = a[i] + (b[i] - a[i]) * blend;
                sums[i][0] += h[i][0] * c;
                sums[i][1] += h[i][1] * c;
            }
        }
        [0, 1].map(|c| sums.iter().map(|s| s[c]).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Signal to error ratio in dB of a sine resampled by `step`, after fitting its level and phase.
    fn quality_db(cycles_per_input: f64, step: f64) -> f64 {
        let mut r = Resampler::new(Quality::HIGH, step, 1);
        let (mut position, mut next, mut out) = (0f64, 0u64, vec![]);
        for _ in 0..20_000 {
            position += step;
            while position >= 1.0 {
                r.push(|_| [(next as f64 * cycles_per_input * 2.0 * PI).sin() as f32; 2]);
                next += 1;
                position -= 1.0;
            }
            out.push(r.sample(0, position)[0] as f64);
        }
        let out = &out[2000..];
        let w = cycles_per_input * step * 2.0 * PI;
        let (mut ss, mut cc, mut sc, mut ys, mut yc) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (i, y) in out.iter().enumerate() {
            let (s, c) = (i as f64 * w).sin_cos();
            (ss, cc, sc, ys, yc) = (ss + s * s, cc + c * c, sc + s * c, ys + y * s, yc + y * c);
        }
        let det = ss * cc - sc * sc;
        let (a, b) = ((ys * cc - yc * sc) / det, (yc * ss - ys * sc) / det);
        let error: f64 = out
            .iter()
            .enumerate()
            .map(|(i, y)| {
                let (s, c) = (i as f64 * w).sin_cos();
                (y - a * s - b * c).powi(2)
            })
            .sum();
        10.0 * ((a * a + b * b) / 2.0 * out.len() as f64 / error).log10()
    }

    #[test]
    fn tones_come_through_cleanly() {
        for (hz, from, to) in [
            (997.0, 48_000.0, 48_000.0 * 1.0001),
            (10_000.0, 48_000.0, 48_000.0 * 0.9999),
            (15_000.0, 44_100.0, 48_000.0),
            (997.0, 96_000.0, 48_000.0),
            (997.0, 16_000.0, 48_000.0),
        ] {
            let db = quality_db(hz / from, from / to);
            assert!(db > 85.0, "{hz} Hz, {from} to {to}: {db:.1} dB");
        }
    }
}

use crate::resample::{Quality, Resampler};
use crate::{Engine, Frame, MAX_BLOCK};

/// Lets a device of any sample rate run the engine, which keeps its own rate.
pub struct Master {
    step: f64,
    fraction: f64,
    /// None if the rates are the same
    resampler: Option<Resampler>,
    rendered: Box<[Frame]>,
    pairs: usize,
}

impl Master {
    /// For a device with so many pairs of channels.
    pub fn new(engine_rate: u32, device_rate: u32, pairs: usize) -> Self {
        let step = engine_rate as f64 / device_rate as f64;
        Self {
            step,
            fraction: 0.0,
            resampler: (engine_rate != device_rate).then(|| Resampler::new(Quality::HIGH, step, pairs)),
            rendered: vec![[0.0; 2]; ((MAX_BLOCK as f64 * step) as usize + 2) * pairs].into(),
            pairs,
        }
    }

    /// Frames of the engine's between a sample being mixed and leaving here.
    pub fn delay(&self) -> usize {
        self.resampler.as_ref().map_or(0, Resampler::delay)
    }

    /// Fills `out` with what goes to an output, making the engine mix exactly as much as that takes. The pairs of each
    /// frame come one after the other.
    pub fn render(&mut self, engine: &mut Engine, output: usize, out: &mut [Frame], now_ns: u64) {
        let pairs = self.pairs;
        self.render_with(out, |out| engine.render(Some(output), out, pairs, now_ns));
    }
    /// The same, if `mix` makes the engine do it.
    pub(crate) fn render_with(&mut self, out: &mut [Frame], mut mix: impl FnMut(&mut [Frame])) {
        let Some(resampler) = &mut self.resampler else {
            return mix(out);
        };
        for out in out.chunks_mut(MAX_BLOCK * self.pairs) {
            // counted the same way as below, so that rounding can't make them differ
            let mut fraction = self.fraction;
            let mut needed = 0;
            for _ in 0..out.len() / self.pairs {
                fraction += self.step;
                needed += fraction as usize;
                fraction = fraction.fract();
            }
            let rendered = &mut self.rendered[..needed * self.pairs];
            mix(rendered);
            let mut next = rendered.chunks_exact(self.pairs);
            for frame in out.chunks_exact_mut(self.pairs) {
                self.fraction += self.step;
                next.by_ref().take(self.fraction as usize).for_each(|f| resampler.push(|pair| f[pair]));
                self.fraction = self.fraction.fract();
                for (pair, frame) in frame.iter_mut().enumerate() {
                    *frame = resampler.sample(pair, self.fraction);
                }
            }
        }
    }
}

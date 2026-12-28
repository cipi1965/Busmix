use crate::resample::{Quality, Resampler};
use crate::{Engine, Frame, MAX_BLOCK};

/// Lets a device of any sample rate run the engine, which keeps its own rate.
pub struct Master {
    step: f64,
    fraction: f64,
    /// None if the rates are the same
    resampler: Option<Resampler>,
    rendered: Box<[Frame]>,
}

impl Master {
    pub fn new(engine_rate: u32, device_rate: u32) -> Self {
        let step = engine_rate as f64 / device_rate as f64;
        Self {
            step,
            fraction: 0.0,
            resampler: (engine_rate != device_rate).then(|| Resampler::new(Quality::HIGH, step)),
            rendered: vec![[0.0; 2]; (MAX_BLOCK as f64 * step) as usize + 2].into(),
        }
    }

    /// Fills `out` with a bus (or silence), making the engine mix exactly as much as that takes.
    pub fn render(&mut self, engine: &mut Engine, bus: Option<usize>, out: &mut [Frame], now_ns: u64) {
        let Some(resampler) = &mut self.resampler else {
            return engine.render(bus, out, now_ns);
        };
        for out in out.chunks_mut(MAX_BLOCK) {
            // counted the same way as below, so that rounding can't make them differ
            let mut fraction = self.fraction;
            let mut needed = 0;
            for _ in 0..out.len() {
                fraction += self.step;
                needed += fraction as usize;
                fraction = fraction.fract();
            }
            let rendered = &mut self.rendered[..needed];
            engine.render(bus, rendered, now_ns);
            let mut next = rendered.iter();
            for frame in out {
                self.fraction += self.step;
                next.by_ref().take(self.fraction as usize).for_each(|f| resampler.push(*f));
                self.fraction = self.fraction.fract();
                *frame = resampler.sample(self.fraction);
            }
        }
    }
}

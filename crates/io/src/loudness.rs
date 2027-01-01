//! Measures the loudness of strips, for as long as somebody wants to know or looks at it.

use busmix_engine::{Loudness, Measured, STRIPS, Steps};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long it goes on after the last look
const WATCHED: Duration = Duration::from_secs(2);

/// What to do with the whole programme
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Measure {
    /// From nothing
    Start,
    Stop,
    /// With what was there when it was stopped
    GoOn,
}

struct Meter {
    loudness: Loudness,
    watched: Option<Instant>,
}

/// By the place of the strip
#[derive(Default)]
pub(crate) struct Meters(HashMap<usize, Meter>);

impl Meters {
    fn get(&mut self, strip: usize, steps: &Steps) -> &mut Meter {
        let new = || Meter { loudness: Loudness::new(steps), watched: None };
        let meter = self.0.entry(strip).or_insert_with(new);
        if !steps.is_on() {
            meter.loudness.resume(steps);
            steps.set_on(true);
        }
        meter
    }
    pub fn measure(&mut self, strip: usize, steps: &Steps, what: Measure) {
        if what == Measure::Stop {
            if let Some(meter) = self.0.get_mut(&strip) {
                meter.loudness.read(steps);
                meter.loudness.set_on(false);
            }
            return;
        }
        let loudness = &mut self.get(strip, steps).loudness;
        // what came before isn't part of it
        loudness.read(steps);
        match what {
            Measure::Start => loudness.start(),
            _ => loudness.set_on(true),
        }
    }
    pub fn watch(&mut self, strip: usize, steps: &Steps) {
        self.get(strip, steps).watched = Some(Instant::now());
    }
    pub fn measured(&mut self, strip: usize, steps: &Steps) -> Measured {
        let Some(meter) = self.0.get_mut(&strip) else { return Measured::default() };
        if steps.is_on() {
            meter.loudness.read(steps);
        }
        meter.loudness.measured()
    }
    pub fn is_on(&self, strip: usize) -> bool {
        self.0.get(&strip).is_some_and(|m| m.loudness.is_on())
    }
    pub fn course(&self, strip: usize) -> Vec<[f32; 2]> {
        self.0.get(&strip).map_or_else(Vec::new, |m| m.loudness.course().collect())
    }
    pub fn forget(&mut self, strip: usize) {
        self.0.remove(&strip);
    }
    /// Reads all of them, and lets those rest that nobody needs. To be called every few seconds at least.
    pub fn tidy<'a>(&mut self, steps: impl Fn(usize) -> &'a Steps) {
        self.0.retain(|strip, meter| {
            debug_assert!(*strip < STRIPS);
            let steps = steps(*strip);
            if steps.is_on() {
                meter.loudness.read(steps);
            }
            meter.watched = meter.watched.filter(|w| w.elapsed() < WATCHED);
            let used = meter.loudness.is_on() || meter.watched.is_some();
            steps.set_on(used);
            used || meter.loudness.measured().seconds > 0.0
        });
    }
}

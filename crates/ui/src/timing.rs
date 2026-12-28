use std::time::{Duration, Instant};

/// How smoothly the window draws.
pub struct Timing {
    /// Keep all intervals, for a report
    record: bool,
    started: Instant,
    last: Option<Instant>,
    intervals: Vec<Duration>,
}

impl Timing {
    pub fn new(record: bool) -> Self {
        Self { record, started: Instant::now(), last: None, intervals: vec![] }
    }
    pub fn elapsed(&self) -> f32 {
        self.started.elapsed().as_secs_f32()
    }
    /// The time since the last frame.
    pub fn frame(&mut self) -> Duration {
        let now = Instant::now();
        let interval = self.last.replace(now).map_or(Duration::ZERO, |last| now - last);
        // opening the window doesn't count
        if self.record && self.elapsed() > 1.0 && self.intervals.len() < 1_000_000 {
            self.intervals.push(interval);
        }
        interval
    }
    pub fn report(&self) -> String {
        let mut all: Vec<f64> = self.intervals.iter().map(|d| d.as_secs_f64() * 1e3).collect();
        if all.is_empty() {
            return "no frames drawn".into();
        }
        all.sort_by(f64::total_cmp);
        let at = |p: f64| all[((all.len() - 1) as f64 * p) as usize];
        let late = all.iter().filter(|ms| **ms > 34.0).count();
        format!(
            "{} frames, {:.0} per second; interval: median {:.1} ms, 99% {:.1} ms, longest {:.1} ms; {late} over 34 ms",
            all.len(),
            1e3 * all.len() as f64 / all.iter().sum::<f64>(),
            at(0.5),
            at(0.99),
            at(1.0),
        )
    }
}

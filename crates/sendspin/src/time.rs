//! What a server's clock shows, from messages that go there and back.

/// All times are in microseconds.
#[derive(Clone, Debug)]
pub(crate) struct Clock {
    /// The server's clock minus ours, and how fast that changes
    offset: f64,
    drift: f64,
    /// How sure both are
    offsets: f64,
    both: f64,
    drifts: f64,
    last: i64,
    pub count: u32,
    drifting: bool,
}

/// From the specification
const DRIFTING: f64 = 1e-11;
const FORGET: f64 = 2.0;
const FAR: f64 = 3.0;
const KNOWN: u32 = 100;
const SIGNIFICANT: f64 = 2.0;
const SCALE: f64 = 0.5;

/// One message there and back
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Measured {
    offset: i64,
    /// At most so far off
    pub error: i64,
    at: i64,
}

impl Measured {
    /// When we sent it, the server got it, the server answered, and we got that
    pub fn new([sent, got, answered, back]: [i64; 4]) -> Self {
        // a server can say anything
        let less = i64::saturating_sub;
        Self {
            offset: less(got, sent).saturating_add(less(answered, back)) / 2,
            error: less(less(back, sent), less(answered, got)) / 2,
            at: back,
        }
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            offset: 0.0,
            drift: 0.0,
            offsets: f64::INFINITY,
            both: 0.0,
            drifts: 0.0,
            last: 0,
            count: 0,
            drifting: false,
        }
    }
}

impl Clock {
    pub fn learn(&mut self, Measured { offset, error, at }: Measured) {
        if at <= self.last || error <= 0 {
            return;
        }
        let since = (at - self.last) as f64;
        self.last = at;
        let (measured, error) = (offset as f64, error as f64);
        let noise = (SCALE * error).powi(2);
        if self.count < 2 {
            if self.count == 1 {
                self.drift = (measured - self.offset) / since;
                self.drifts = (self.offsets + noise) / (since * since);
            }
            (self.offset, self.offsets) = (measured, noise);
            self.count += 1;
            return;
        }
        let expected = self.offset + self.drift * since;
        let mut offsets = self.offsets + 2.0 * self.both * since + self.drifts * since * since;
        let mut both = self.both + self.drifts * since;
        let mut drifts = self.drifts + DRIFTING * DRIFTING * since;
        let off = measured - expected;
        if self.count < KNOWN {
            self.count += 1;
        } else if off.abs() > FAR * error {
            (offsets, both, drifts) = (offsets * FORGET * FORGET, both * FORGET * FORGET, drifts * FORGET * FORGET);
        }
        let [by_offset, by_drift] = [offsets, both].map(|x| x / (offsets + noise));
        self.offset = expected + by_offset * off;
        self.drift += by_drift * off;
        self.offsets = offsets - by_offset * offsets;
        self.both = both - by_drift * offsets;
        self.drifts = drifts - by_drift * both;
        self.drifting = self.drift.powi(2) > SIGNIFICANT.powi(2) * self.drifts;
    }

    fn drift(&self) -> f64 {
        if self.drifting { self.drift } else { 0.0 }
    }
    /// What the server's clock shows when ours shows this
    pub fn there(&self, here: f64) -> f64 {
        here + self.offset + self.drift() * (here - self.last as f64)
    }
    pub fn here(&self, there: f64) -> f64 {
        (there - self.offset + self.drift() * self.last as f64) / (1.0 + self.drift())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_finds_another_clock() {
        // 40 ppm faster, and messages that take 0.1 to 2 ms, longer on the way back
        let real = |here: f64| here * 1.000_04 + 5e9;
        let mut clock = Clock::default();
        let mut random = 1u32;
        let mut delay = |most: f64| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            100.0 + (random >> 8) as f64 / (1 << 24) as f64 * most
        };
        for burst in 1..200 {
            let sent = burst as f64 * 5e6;
            let one = (0..8).map(|_| {
                let (go, back) = (delay(1000.0), delay(1900.0));
                let (got, answered) = (real(sent + go), real(sent + go + 50.0));
                Measured::new([sent, got, answered, sent + go + 50.0 + back].map(|t| t as i64))
            });
            clock.learn(one.min_by_key(|m| m.error).unwrap());
            let now = sent + 4e6;
            let off = clock.there(now) - real(now);
            assert!(burst < 5 || off.abs() < 500.0, "{off} after {burst}");
            assert!((clock.here(clock.there(now)) - now).abs() < 0.01);
        }
        assert!(clock.drifting && (clock.drift - 40e-6).abs() < 1e-6, "{clock:?}");
    }

    #[test]
    fn what_cant_be_is_ignored() {
        let mut clock = Clock::default();
        clock.learn(Measured::new([100, 5000, 5100, 200]));
        assert_eq!(clock.count, 0);
        clock.learn(Measured::new([i64::MIN, i64::MAX, i64::MIN, i64::MAX]));
        clock.learn(Measured::new([1000, 5000, 5100, 1300]));
        assert!(clock.there(1300.0).is_finite());
    }
}

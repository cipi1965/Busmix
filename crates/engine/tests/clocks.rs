//! Two simulated devices, each with its own clock, joined by a link.

use busmix_engine::{Frame, LinkStats, Quality, link_with};
use std::f64::consts::TAU;

/// Repeatable pseudo-random numbers from 0 to 1.
struct Random(u64);
impl Random {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[derive(Clone, Copy)]
struct Device {
    rate: u32,
    /// how far its clock is off, in parts per million
    ppm: f64,
    block: usize,
    /// callbacks come up to this much late
    jitter_ms: f64,
}

struct Simulation {
    sender: Device,
    receiver: Device,
    seconds: f64,
    quality: Quality,
    hz: f64,
    /// the sender does nothing from and until
    pause: Option<(f64, f64)>,
    /// the receiver does nothing from and until
    away: Option<(f64, f64)>,
}

struct Outcome {
    stats: LinkStats,
    /// samples that don't continue the tone, after the first two seconds
    glitches: u64,
    /// the largest step between two samples
    largest_step: f32,
    delay_ms: (f64, f64),
    silent_at_end: bool,
}

fn run(s: Simulation) -> Outcome {
    let (mut tx, mut rx) = link_with(s.sender.rate, s.receiver.rate, s.quality);
    let stats = rx.stats();
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let period = |d: Device| d.block as f64 / (d.rate as f64 * (1.0 + d.ppm / 1e6));
    let (send_every, pull_every) = (period(s.sender), period(s.receiver));
    let mut out = vec![[0f32; 2]; s.receiver.block];
    let (mut sends, mut pulls, mut sent) = (1u64, 1u64, 0u64);
    let late = |r: &mut Random, d: Device| r.next().powi(8) * d.jitter_ms / 1e3;
    let mut next_send = send_every;
    let mut next_pull = pull_every * 0.37;
    let k = 2.0 * (s.hz / s.receiver.rate as f64 * TAU).cos();
    let (mut a, mut b) = (0f64, 0f64);
    let mut outcome = Outcome { stats, glitches: 0, largest_step: 0.0, delay_ms: (f64::MAX, 0.0), silent_at_end: true };
    while next_pull < s.seconds {
        if next_send <= next_pull {
            if !s.pause.is_some_and(|(from, to)| (from..to).contains(&next_send)) {
                let first = sent;
                let rate = s.sender.rate as u64;
                tx.push(
                    (0..s.sender.block).map(|i| {
                        let phase = ((first + i as u64) as f64 * s.hz / rate as f64).fract();
                        [((phase * TAU).sin() * 0.25) as f32; 2]
                    }),
                    (next_send * 1e9) as u64,
                );
                sent += s.sender.block as u64;
            }
            sends += 1;
            next_send = sends as f64 * send_every + late(&mut random, s.sender);
        } else if s.away.is_some_and(|(from, to)| (from..to).contains(&next_pull)) {
            pulls += 1;
            next_pull = (pulls as f64 - 0.63) * pull_every;
        } else {
            rx.pull(&mut out, (next_pull * 1e9) as u64);
            for [x, _] in &out {
                let x = *x as f64;
                outcome.largest_step = outcome.largest_step.max((x - a).abs() as f32);
                if next_pull > 2.0 {
                    outcome.glitches += ((x - k * a + b).abs() > 0.001) as u64;
                }
                (b, a) = (a, x);
            }
            if next_pull > 2.0 {
                let ms = outcome.stats.delay() / s.sender.rate as f64 * 1e3;
                outcome.delay_ms = (outcome.delay_ms.0.min(ms), outcome.delay_ms.1.max(ms));
            }
            pulls += 1;
            next_pull = (pulls as f64 - 0.63) * pull_every + late(&mut random, s.receiver);
        }
    }
    outcome.silent_at_end = out.iter().all(|f: &Frame| f[0].abs() < 1e-4);
    outcome
}

const fn device(rate: u32, ppm: f64, block: usize, jitter_ms: f64) -> Device {
    Device { rate, ppm, block, jitter_ms }
}

const PAIRS: [(Device, Device); 8] = [
    (device(48_000, 0.0, 480, 0.0), device(48_000, 0.0, 480, 0.0)),
    (device(48_000, 100.0, 480, 1.0), device(48_000, -100.0, 480, 1.0)),
    (device(48_000, -100.0, 480, 1.0), device(48_000, 100.0, 480, 1.0)),
    (device(48_000, 30.0, 512, 1.5), device(48_000, -20.0, 128, 0.5)),
    (device(44_100, -50.0, 441, 1.0), device(48_000, 50.0, 512, 1.0)),
    (device(48_000, 50.0, 128, 1.0), device(44_100, 0.0, 1024, 1.0)),
    (device(96_000, 20.0, 960, 1.0), device(48_000, -80.0, 480, 1.0)),
    (device(16_000, -80.0, 320, 1.5), device(48_000, 10.0, 480, 1.0)),
];

fn each_pair(seconds: f64, quality: Quality, hz: f64) {
    std::thread::scope(|scope| {
        for (n, (sender, receiver)) in PAIRS.into_iter().enumerate() {
            // the draft filter can't triple a rate cleanly
            let quality = if receiver.rate > 2 * sender.rate { Quality::HIGH } else { quality };
            scope.spawn(move || {
                let o = run(Simulation { sender, receiver, seconds, quality, hz, pause: None, away: None });
                let off = o.stats.drift_ppm() - (sender.ppm - receiver.ppm);
                println!(
                    "pair {n}: delay {:.1} to {:.1} ms, drift off by {off:.1} ppm, {} glitches",
                    o.delay_ms.0, o.delay_ms.1, o.glitches
                );
                assert_eq!((o.stats.underruns(), o.stats.resyncs(), o.stats.dropped()), (0, 0, 0), "pair {n}");
                assert_eq!(o.glitches, 0, "pair {n}");
                assert!(off.abs() < 20.0, "pair {n}: drift off by {off} ppm");
                assert!(o.delay_ms.1 - o.delay_ms.0 < 6.0, "pair {n}: delay wanders {:?} ms", o.delay_ms);
            });
        }
    });
}

#[test]
fn different_clocks_never_glitch() {
    each_pair(120.0, Quality::HIGH, 997.0);
}

/// Run with `cargo test --release -- --ignored`.
#[test]
#[ignore = "slow: 24 simulated hours for each pair"]
fn different_clocks_never_glitch_for_a_day() {
    each_pair(86_400.0, Quality::DRAFT, 100.0);
}

#[test]
fn a_device_that_stops_and_returns_recovers_without_a_click() {
    let (sender, receiver) = PAIRS[1];
    let sim = |seconds| Simulation {
        sender,
        receiver,
        seconds,
        quality: Quality::HIGH,
        hz: 997.0,
        pause: Some((5.0, 9.0)),
        away: None,
    };
    let during = run(sim(8.0));
    assert!(during.silent_at_end);
    let after = run(sim(20.0));
    assert!(!after.silent_at_end);
    // the tone itself moves by up to 0.033 per sample
    assert!(after.largest_step < 0.04, "a click of {}", after.largest_step);
    assert!(after.stats.underruns() <= 1, "{} underruns", after.stats.underruns());
}

#[test]
fn very_late_callbacks_are_learned_from() {
    let (mut sender, receiver) = PAIRS[1];
    sender.jitter_ms = 9.0;
    let o = run(Simulation {
        sender,
        receiver,
        seconds: 300.0,
        quality: Quality::DRAFT,
        hz: 100.0,
        pause: None,
        away: None,
    });
    println!("{} underruns, delay up to {:.1} ms", o.stats.underruns(), o.delay_ms.1);
    assert!(o.stats.underruns() <= 5, "{} underruns", o.stats.underruns());
}

/// As Core Audio does after a device's sample rate has changed. Catching up must not go too far.
#[test]
fn a_receiver_that_misses_a_moment_doesnt_run_dry_later() {
    for (n, (sender, receiver)) in PAIRS.into_iter().enumerate() {
        // the draft filter can't triple a rate cleanly
        let quality = if receiver.rate > 2 * sender.rate { Quality::HIGH } else { Quality::DRAFT };
        for ms in [10.0, 31.0, 60.0] {
            let away = Some((0.4, 0.4 + ms / 1e3));
            let o = run(Simulation { sender, receiver, seconds: 90.0, quality, hz: 100.0, pause: None, away });
            let off = o.stats.drift_ppm() - (sender.ppm - receiver.ppm);
            println!("pair {n}, {ms} ms: {} underruns, {} glitches, {off:.0} ppm off", o.stats.underruns(), o.glitches);
            assert_eq!((o.stats.underruns(), o.stats.resyncs(), o.glitches), (0, 0, 0), "pair {n}, {ms} ms");
            assert!(off.abs() < 60.0, "pair {n}, {ms} ms: {off} ppm off");
        }
    }
}

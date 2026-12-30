//! How much of one processor core the mixer takes, without any devices:
//!
//!     cargo run --release -p busmix-engine --example cost

use busmix_engine::*;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

const BLOCK: usize = 128;
const RATE: u32 = 48_000;

/// Every band and cut there is
fn use_all(equalizer: &Equalizer) {
    let e = equalizer;
    [&e.cutting, &e.cut_steep, &e.high_cutting, &e.high_cut_steep].iter().for_each(|on| on.store(true, Relaxed));
    [&e.low_gain, &e.low_mid_gain, &e.mid_gain, &e.high_gain].iter().for_each(|gain| gain.set(3.0));
}

/// The best of a few runs, in percent of a core
fn cost(inputs: usize, buses: usize, channels: usize, effects: bool, bands: bool) -> f64 {
    let controls = Arc::new(Controls::default());
    let (mut engine, mut patch) = engine(RATE, controls.clone());
    let all: Vec<_> = (0..channels).collect();
    let pairs = channels / 2;
    for b in 0..buses {
        controls.open_bus(b);
        controls.buses[b].width.set(channels);
        patch.bus(b, Some((b, Tap::to_device(channels, &all)))).unwrap();
        let own = &controls.buses[b].effects;
        [&own.noise.on, &own.equalizer.on, &own.compressor.on, &own.limiter.on]
            .iter()
            .for_each(|on| on.store(effects, Relaxed));
        own.equalizer.mid_gain.set(3.0);
        if bands {
            use_all(&own.equalizer);
        }
    }
    let mut receivers = vec![];
    for b in 1..buses {
        let (tx, rx) = link_wide(RATE, RATE, pairs);
        patch.output(b, Some(tx)).unwrap();
        receivers.push(rx);
    }
    let mut senders = vec![];
    for i in 0..inputs {
        let (tx, rx) = link_wide(RATE, RATE, pairs);
        patch.feed(i, Some(rx)).unwrap();
        patch.source(i, Some((i, i, Tap::from_device(&all, channels)))).unwrap();
        senders.push(tx);
        let strip = &controls.inputs[i];
        strip.width.set(channels);
        (0..buses).for_each(|b| strip.route(b, true));
        let own = &strip.effects;
        [&own.noise.on, &own.gate.on, &own.equalizer.on, &own.compressor.on, &own.ducking.on]
            .iter()
            .for_each(|on| on.store(effects, Relaxed));
        own.ducking.listens.store(1, Relaxed);
        own.equalizer.mid_gain.set(3.0);
        if bands {
            use_all(&strip.effects.equalizer);
        }
    }
    let mut out = vec![[0.0; 2]; BLOCK * pairs];
    let mut now = 0;
    let mut run = |seconds: usize| {
        let blocks = seconds * RATE as usize / BLOCK;
        let mut spent = 0.0;
        for n in 0..blocks {
            now += BLOCK as u64 * 1_000_000_000 / RATE as u64;
            for tx in &mut senders {
                tx.push((0..BLOCK * pairs).map(|i| [((n * BLOCK + i / pairs) as f32 * 0.05).sin() * 0.3; 2]), now);
            }
            let started = Instant::now();
            engine.render(Some(0), &mut out, pairs, now);
            spent += started.elapsed().as_secs_f64();
            receivers.iter_mut().for_each(|rx| rx.pull(&mut out, now));
        }
        spent / seconds as f64 * 100.0
    };
    run(1);
    (0..5).map(|_| run(4)).fold(f64::MAX, f64::min)
}

fn main() {
    for (inputs, buses, channels) in [(4, 3, 2), (16, 8, 2), (4, 3, 8)] {
        for (effects, bands, with) in [
            (false, false, "without effects"),
            (true, false, "with all effects"),
            (true, true, "with all effects and all bands"),
        ] {
            let cost = cost(inputs, buses, channels, effects, bands);
            println!("{inputs} inputs to {buses} buses, {channels} channels, {with}: {cost:.2} %");
        }
    }
}

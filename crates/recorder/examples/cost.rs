//! How much of one processor core a recording takes:
//!
//!     cargo run --release -p busmix-recorder --example cost

use busmix_engine::{Drain, Frame};
use busmix_recorder::*;
use std::time::Instant;

fn main() {
    const SECONDS: usize = 10;
    for (count, rate) in [(2, 48_000), (8, 48_000), (8, 192_000)] {
        for kind in Kind::ALL.into_iter().filter(|k| k.fits(count)) {
            let path = std::env::temp_dir().join(format!("busmix-cost-{}.{}", std::process::id(), kind.extension()));
            let (recording, mut tap) =
                Recording::start(&path, Format::of(kind), Channels { count, sides_first: true }, rate).unwrap();
            let frames = 2 * rate as usize;
            let mut noise = 1u32;
            let sound: Vec<Frame> = (0..frames * count / 2)
                .map(|i| {
                    noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    [(i as f32 * 0.03).sin() * 0.3 + noise as f32 / u32::MAX as f32 * 0.01; 2]
                })
                .collect();
            let started = Instant::now();
            for part in 0..SECONDS / 2 {
                tap.send(&sound, u32::MAX);
                while recording.progress().length.as_secs() < 2 * (part as u64 + 1) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            let bytes = recording.finish().bytes;
            // it also waits between blocks, so this is the most it can be
            let cost = started.elapsed().as_secs_f64() / SECONDS as f64 * 100.0;
            println!("{}, {count} channels, {rate} Hz: at most {cost:.1} %, {} kB/s", kind.name(), bytes / 10_000);
            let _ = std::fs::remove_file(&path);
        }
    }
}

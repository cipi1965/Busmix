//! Plays a tone, and checks one for gaps. Run as separate programs, they stand in for the applications around the mixer.

use crate::wait;
use busmix_io::{Result, Sound, Stream, platform};
use std::f64::consts::TAU;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn device(wanted: &str, input: bool) -> Result<String> {
    let all = platform::devices()?;
    let found = all.iter().filter(|d| if input { d.inputs > 0 } else { d.outputs > 0 }).find(|d| match wanted {
        "default" => {
            if input {
                d.default_input
            } else {
                d.default_output
            }
        }
        _ => d.id == wanted || d.name == wanted || d.name.starts_with(&format!("{wanted} (")),
    });
    Ok(found.ok_or(format!("no device {wanted:?}"))?.id.clone())
}

fn end(seconds: Option<f64>) -> Option<Instant> {
    seconds.map(|s| Instant::now() + Duration::from_secs_f64(s))
}

fn follow(stream: &mut Stream, end: Option<Instant>) -> Result<()> {
    while wait(Duration::from_millis(200), end) {
        if let Some(problem) = stream.failure() {
            return Err(problem);
        }
    }
    Ok(())
}

pub fn play(name: &str, hz: f64, db: f64, delay: f64, seconds: Option<f64>) -> Result<()> {
    let level = 10f64.powf(db / 20.0);
    let mut stream = platform::open_output(&device(name, false)?, Sound::default(), |rate| {
        let (step, mut position) = (hz / rate as f64, 0u64);
        let silent = (delay * rate as f64) as u64;
        Box::new(move |out, _| {
            for frame in out {
                let phase = (position.saturating_sub(silent) as f64 * step).fract();
                *frame = [((phase * TAU).sin() * level) as f32; 2];
                position += 1;
            }
        })
    })?;
    println!("playing {hz} Hz at {db} dB to {name}");
    follow(&mut stream, end(seconds))
}

#[derive(Default)]
struct Heard {
    frames: AtomicU64,
    glitches: AtomicU64,
    peak: AtomicU64,
    /// Seconds into the recording of the first few
    when: Mutex<Vec<f64>>,
    /// Peak of each second, in dB
    levels: Mutex<Vec<f64>>,
}

pub fn listen(name: &str, app: Option<&str>, hz: f64, db: f64, settle: f64, seconds: f64) -> Result<()> {
    let heard = Arc::new(Heard::default());
    let shared = heard.clone();
    let make = |rate: u32| -> busmix_io::InputFn {
        // each sample of a tone follows from the two before
        let k = 2.0 * (hz / rate as f64 * TAU).cos();
        let skip = (settle * rate as f64) as u64;
        let (mut a, mut b, mut peak, mut second, mut n) = (0f64, 0f64, 0f64, 0f64, 0u64);
        Box::new(move |frames, _| {
            for [x, _] in frames {
                let x = *x as f64;
                n += 1;
                second = second.max(x.abs());
                if n > skip / 2 {
                    peak = peak.max(x.abs());
                }
                if n % rate as u64 == 0 {
                    if let Ok(mut levels) = shared.levels.try_lock() {
                        levels.push((20.0 * second.max(1e-9).log10()).round());
                    }
                    second = 0.0;
                }
                if n > skip {
                    shared.frames.fetch_add(1, Relaxed);
                    if (x - k * a + b).abs() > peak * 0.004 + 1e-7 {
                        shared.glitches.fetch_add(1, Relaxed);
                        // recording a failure may cost a little time
                        if let Ok(mut when) = shared.when.try_lock()
                            && when.len() < 20
                        {
                            when.push(n as f64 / rate as f64);
                        }
                    }
                }
                (b, a) = (a, x);
            }
            shared.peak.store(peak.to_bits(), Relaxed);
        })
    };
    let mut stream = match app {
        Some(app) => platform::open_app(app, true, Sound::default(), make)?,
        None => platform::open_input(&device(name, true)?, Sound::default(), make)?,
    };
    follow(&mut stream, end(Some(settle + seconds)))?;
    let (peak, glitches) = (f64::from_bits(heard.peak.load(Relaxed)), heard.glitches.load(Relaxed));
    println!(
        "{} frames at {} Hz, peak {:.1} dB, {glitches} wrong samples, {} gaps reported by the system",
        heard.frames.load(Relaxed),
        stream.rate,
        20.0 * peak.max(1e-9).log10(),
        stream.activity.lost.load(Relaxed),
    );
    println!("level each second: {:?}", heard.levels.lock().unwrap_or_else(|e| e.into_inner()));
    let level = 20.0 * peak.max(1e-9).log10();
    if peak > 0.0 && (level - db).abs() > 0.5 {
        return Err(format!("the level is {level:.1} dB instead of {db}"));
    }
    if peak == 0.0 {
        return Err("only silence: nothing plays, or recording isn't allowed".into());
    }
    if glitches > 0 {
        return Err(format!(
            "the tone had gaps, first at {:.3?} s",
            heard.when.lock().unwrap_or_else(|e| e.into_inner())
        ));
    }
    Ok(())
}

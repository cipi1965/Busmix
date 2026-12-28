//! Plays a tone, and checks one for gaps. Run as separate programs, they stand in for the applications around the mixer.

use crate::wait;
use busmix_io::{Result, Shape, Sound, Stream, platform};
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

/// The tone, or tones, to play or expect.
#[derive(Clone, Copy)]
pub struct Tones {
    /// In the first channel
    pub hz: f64,
    /// How much higher each channel is than the one before
    pub apart: f64,
    pub db: f64,
}

impl Tones {
    /// Cycles for each frame, by channel
    fn steps(self, shape: Shape) -> Vec<f64> {
        (0..shape.channels).map(|c| (self.hz + self.apart * c as f64) / shape.rate as f64).collect()
    }
}

pub fn play(name: &str, tones: Tones, delay: f64, seconds: Option<f64>) -> Result<()> {
    let level = 10f64.powf(tones.db / 20.0);
    let mut channels = 0;
    let mut stream = platform::open_output(&device(name, false)?, Sound::default(), |shape| {
        channels = shape.channels;
        let (steps, mut position) = (tones.steps(shape), 0u64);
        let silent = (delay * shape.rate as f64) as u64;
        Box::new(move |out, _| {
            for frame in out.chunks_exact_mut(shape.pairs()) {
                for (sample, step) in frame.as_flattened_mut().iter_mut().zip(&steps) {
                    let phase = (position.saturating_sub(silent) as f64 * step).fract();
                    *sample = ((phase * TAU).sin() * level) as f32;
                }
                position += 1;
            }
        })
    })?;
    println!("playing {} Hz at {} dB to {name}, {channels} channels", tones.hz, tones.db);
    follow(&mut stream, end(seconds))
}

#[derive(Default)]
struct Heard {
    frames: AtomicU64,
    glitches: AtomicU64,
    /// Of each channel
    peaks: Mutex<Vec<f64>>,
    /// Seconds into the recording of the first few
    when: Mutex<Vec<f64>>,
    /// Peak of each second, in dB
    levels: Mutex<Vec<f64>>,
}

/// What a channel had last
#[derive(Clone, Default)]
struct Last {
    k: f64,
    a: f64,
    b: f64,
    peak: f64,
}

pub fn listen(name: &str, app: Option<&str>, tones: Tones, settle: f64, seconds: f64) -> Result<()> {
    let heard = Arc::new(Heard::default());
    let shared = heard.clone();
    let make = |shape: Shape| -> busmix_io::InputFn {
        let rate = shape.rate;
        // each sample of a tone follows from the two before
        let last = |step: f64| Last { k: 2.0 * (step * TAU).cos(), ..Default::default() };
        let mut all: Vec<_> = tones.steps(shape).into_iter().map(last).collect();
        let skip = (settle * rate as f64) as u64;
        let (mut second, mut n) = (0f64, 0u64);
        Box::new(move |frames, _| {
            for frame in frames.chunks_exact(shape.pairs()) {
                n += 1;
                let mut wrong = false;
                for (x, last) in frame.as_flattened().iter().zip(&mut all) {
                    let x = *x as f64;
                    second = second.max(x.abs());
                    if n > skip / 2 {
                        last.peak = last.peak.max(x.abs());
                    }
                    wrong |= n > skip && (x - last.k * last.a + last.b).abs() > last.peak * 0.004 + 1e-7;
                    (last.b, last.a) = (last.a, x);
                }
                if n % rate as u64 == 0 {
                    if let Ok(mut levels) = shared.levels.try_lock() {
                        levels.push((20.0 * second.max(1e-9).log10()).round());
                    }
                    second = 0.0;
                }
                if n > skip {
                    shared.frames.fetch_add(1, Relaxed);
                }
                if wrong {
                    shared.glitches.fetch_add(1, Relaxed);
                    // recording a failure may cost a little time
                    if let Ok(mut when) = shared.when.try_lock()
                        && when.len() < 20
                    {
                        when.push(n as f64 / rate as f64);
                    }
                }
            }
            if let Ok(mut peaks) = shared.peaks.try_lock() {
                peaks.clear();
                peaks.extend(all.iter().map(|l| l.peak));
            }
        })
    };
    let mut stream = match app {
        Some(app) => platform::open_app(app, true, Sound::default(), make)?,
        None => platform::open_input(&device(name, true)?, Sound::default(), make)?,
    };
    follow(&mut stream, end(Some(settle + seconds)))?;
    let decibels = |p: &f64| (20.0 * p.max(1e-9).log10() * 10.0).round() / 10.0;
    let peaks: Vec<_> = heard.peaks.lock().unwrap_or_else(|e| e.into_inner()).iter().map(decibels).collect();
    let glitches = heard.glitches.load(Relaxed);
    println!(
        "{} frames at {} Hz, peaks {peaks:?} dB, {glitches} wrong samples, {} gaps reported by the system",
        heard.frames.load(Relaxed),
        stream.shape.rate,
        stream.activity.lost.load(Relaxed),
    );
    println!("level each second: {:?}", heard.levels.lock().unwrap_or_else(|e| e.into_inner()));
    if peaks.iter().all(|p| *p < -150.0) {
        return Err("only silence: nothing plays, or recording isn't allowed".into());
    }
    if let Some(level) = peaks.iter().find(|p| (**p - tones.db).abs() > 0.5) {
        return Err(format!("a level is {level:.1} dB instead of {}", tones.db));
    }
    if glitches > 0 {
        return Err(format!(
            "the tone had gaps, first at {:.3?} s",
            heard.when.lock().unwrap_or_else(|e| e.into_inner())
        ));
    }
    Ok(())
}

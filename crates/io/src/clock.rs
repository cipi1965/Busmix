//! Work that follows the computer's own clock, instead of an audio device's.

use crate::platform;
use crate::stream::{Activity, Backend, InputFn, Shape, Stream};
use busmix_engine::now_ns;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::JoinHandle;
use std::time::Duration;

/// Calls `f` for each block of so many frames at this rate until `stop`, with the time.
pub fn every_block(frames: usize, rate: u32, stop: &AtomicBool, mut f: impl FnMut(u64)) {
    let period = frames as u64 * 1_000_000_000 / rate as u64;
    platform::audio_thread(period);
    let mut next = now_ns();
    while !stop.load(Relaxed) {
        let now = now_ns();
        if now < next {
            platform::sleep(Duration::from_nanos(next - now));
            continue;
        }
        f(now);
        next += period;
        // after the computer slept, don't make up for all of it
        if now > next + 200_000_000 {
            next = now;
        }
    }
}

struct Tone(Arc<AtomicBool>, Option<JoinHandle<()>>);

impl Backend for Tone {
    fn failure(&mut self) -> Option<String> {
        None
    }
}
impl Drop for Tone {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
        if let Some(t) = self.1.take() {
            let _ = t.join();
        }
    }
}

/// A test tone at -20 dB.
pub fn tone(hz: f32, rate: u32, make: impl FnOnce(Shape) -> InputFn) -> Stream {
    let frames = rate as usize / 100;
    let activity = Arc::new(Activity::default());
    let stop = Arc::new(AtomicBool::new(false));
    let shape = Shape::new(rate, 2);
    let mut send = make(shape);
    let thread = std::thread::spawn({
        let (activity, stop) = (activity.clone(), stop.clone());
        move || {
            let mut phase = 0f64;
            let mut block = vec![[0f32; 2]; frames];
            every_block(frames, rate, &stop, |now| {
                for frame in &mut block {
                    phase = (phase + hz as f64 / rate as f64).fract();
                    *frame = [((phase * std::f64::consts::TAU).sin() * 0.1) as f32; 2];
                }
                activity.input(&block, 1);
                send(&block, now);
            });
        }
    });
    Stream::new(shape, activity, Box::new(Tone(stop, Some(thread))))
}

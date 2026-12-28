//! Plugins that do what the worst real ones do, to test with.

use crate::plugin::{Instance, Process, Processor};
use busmix_engine::Frame;
use busmix_plugin_link::Result;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

/// Each goes wrong after this much sound.
const SECONDS: f32 = 0.5;

struct Test {
    processor: Arc<Processor>,
    /// Times it was opened, and all it has to remember
    opened: Arc<AtomicU32>,
}

struct Running {
    does: String,
    opened: Arc<AtomicU32>,
    frames: usize,
    after: usize,
}

fn crash() {
    unsafe { std::ptr::null_mut::<u8>().wrapping_add(8).write_volatile(1) }
}

pub fn load(id: &str, rate: u32, state: Option<&[u8]>) -> Result<Box<dyn Instance>> {
    match id {
        "gain" | "crash" | "hang" | "slow" => {}
        "crash-loading" => crash(),
        _ => return Err("there's no such test".into()),
    }
    let before = state.and_then(|s| std::str::from_utf8(s).ok()?.parse().ok()).unwrap_or(0);
    let opened = Arc::new(AtomicU32::new(before));
    let after = (SECONDS * rate as f32) as usize;
    let running = Running { does: id.into(), opened: opened.clone(), frames: 0, after };
    Ok(Box::new(Test { processor: Processor::new(running), opened }))
}

impl Instance for Test {
    fn processor(&self) -> Arc<Processor> {
        self.processor.clone()
    }
    fn delay(&self) -> u32 {
        64
    }
    fn state(&mut self) -> Option<Vec<u8>> {
        Some(self.opened.load(Relaxed).to_string().into())
    }
    fn open(&mut self, _: &str) -> bool {
        self.opened.fetch_add(1, Relaxed);
        false
    }
    fn has_window(&self) -> bool {
        false
    }
    fn close(&mut self) {}
    fn set_title(&mut self, _: &str) {}
}

impl Process for Running {
    fn run(&mut self, audio: &mut [Frame]) {
        // half as loud, and half again with each opening
        let gain = 0.5f32.powi(1 + self.opened.load(Relaxed) as i32);
        audio.iter_mut().for_each(|f| *f = f.map(|s| s * gain));
        let before = self.frames / self.after;
        self.frames += audio.len();
        if self.frames / self.after == before {
            return;
        }
        match self.does.as_str() {
            "crash" => crash(),
            "hang" => loop {
                std::hint::spin_loop();
            },
            "slow" => std::thread::sleep(Duration::from_millis(60)),
            _ => {}
        }
    }
}

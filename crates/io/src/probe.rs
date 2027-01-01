//! For tests: hears what devices are given, and gives them silence instead.

use busmix_engine::Frame;
use std::sync::Mutex;

/// A device's block
pub struct Heard {
    pub device: u32,
    pub at_ns: u64,
    /// Its first channel
    pub samples: Vec<f32>,
}

/// None while nobody listens
pub static HEARD: Mutex<Option<Vec<Heard>>> = Mutex::new(None);

pub(crate) fn hear(device: u32, block: &mut [Frame], pairs: usize, at_ns: u64) {
    if let Some(heard) = HEARD.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        heard.push(Heard { device, at_ns, samples: block.iter().step_by(pairs).map(|f| f[0]).collect() });
        block.fill([0.0; 2]);
    }
}

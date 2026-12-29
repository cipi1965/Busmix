//! The plugins of a strip, on an audio thread of their own.

use crate::guard;
use crate::plugin::Processor;
use busmix_engine::{Frame, Seam};
use busmix_plugin_link::{Memory, Result, Signal, Work, Worker};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Stage {
    pub key: u64,
    pub processor: Arc<Processor>,
}

type Chain = Vec<Stage>;

/// The main thread's end.
pub struct Lane {
    signal: Arc<Signal>,
    chains: rtrb::Producer<Chain>,
    returned: rtrb::Consumer<Chain>,
}

struct Running {
    rate: u32,
    chain: Chain,
    chains: rtrb::Consumer<Chain>,
    returned: rtrb::Producer<Chain>,
    seam: Seam,
    /// The smallest block so far, or what the setup says
    block: usize,
}

impl Lane {
    /// The thread runs until the program ends.
    pub fn start(memory: Arc<Memory>, index: usize, signal: &str, rate: u32, buffer: u32) -> Result<Self> {
        let signal = Arc::new(Signal::open(signal)?);
        let (chains, new) = rtrb::RingBuffer::new(1);
        let (old, returned) = rtrb::RingBuffer::new(2);
        let mut worker = Worker::new(memory, index, signal.clone());
        let mut running =
            Running { rate, chain: vec![], chains: new, returned: old, seam: Seam::default(), block: buffer as usize };
        let run = move || {
            guard::real_time(buffer as f64 / rate as f64);
            let mut told = running.block;
            loop {
                worker.step(&mut running);
                // the main output can have a buffer of its own; a few samples less make no difference
                if running.block * 5 < told * 4 {
                    told = running.block;
                    guard::hurry(told as f64 / rate as f64);
                }
                running.take_chain();
            }
        };
        let thread = std::thread::Builder::new().name(format!("strip {index}"));
        thread.spawn(run).map_err(|e| e.to_string())?;
        Ok(Self { signal, chains, returned })
    }

    /// Returns once the old chain isn't used any more, or false if a plugin in it doesn't come back.
    pub fn set(&mut self, chain: Chain) -> bool {
        let until = Instant::now() + Duration::from_secs(1);
        if self.chains.push(chain).is_err() {
            return false;
        }
        while Instant::now() < until {
            self.signal.raise();
            if self.returned.pop().is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }
}

impl Running {
    fn take_chain(&mut self) -> bool {
        let Ok(new) = self.chains.pop() else { return false };
        let old = std::mem::replace(&mut self.chain, new);
        // there's room: each is taken back before the next is sent
        let _ = self.returned.push(old);
        true
    }
}

impl Work for Running {
    fn run(&mut self, audio: &mut [Frame], current: &AtomicU64) {
        let changed = self.take_chain();
        self.block = self.block.min(audio.len());
        for stage in &self.chain {
            current.store(stage.key, Release);
            // no other lane has it
            guard::within(stage.key, || unsafe { stage.processor.run(audio) });
        }
        current.store(0, Release);
        self.seam.run(changed, self.rate, audio);
    }
}

use crate::memory::{Memory, NAME, Shared, runs};
use crate::{CHANNELS, Result};
use busmix_engine::{Drain, Frame, Supply};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::*};

/// What a channel is called: its strip, and its number there from 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    pub strip: String,
    pub number: u32,
}

/// The mixer's side.
pub struct Server(Arc<Memory>);

impl Server {
    /// There may be only one.
    pub fn new(memory: Arc<Memory>) -> Self {
        let shared = memory.shared();
        shared.server.store(std::process::id(), Release);
        let server = Self(memory);
        server.forget_blocks();
        server
    }
    /// The engine's blocks may be smaller from now on. Programs find out what they are after a moment.
    pub fn forget_blocks(&self) {
        let shared = self.0.shared();
        shared.block.store(0, Relaxed);
        shared.unit.store(0, Relaxed);
        shared.blocks.fetch_add(1, Release);
    }

    /// Sets the engine's rate and the channels: those programs play to, and those they record from. Programs find out,
    /// and start again if anything is different.
    pub fn set(&self, rate: u32, outputs: &[Name], inputs: &[Name]) -> Result<()> {
        if outputs.len().max(inputs.len()) > CHANNELS {
            return Err(format!("there can be {CHANNELS} channels for DAWs"));
        }
        let shared = self.0.shared();
        let version = shared.table.load(Relaxed);
        let before = crate::client::read(shared);
        if before.is_some_and(|t| t.rate == rate && t.outputs == outputs && t.inputs == inputs) {
            return Ok(());
        }
        // odd if a mixer ended in the middle of this
        let next = (version | 1).wrapping_add(1).max(2);
        shared.table.store(next - 1, Relaxed);
        std::sync::atomic::fence(Release);
        shared.rate.store(rate, Relaxed);
        for (side, names) in shared.sides.iter().zip([outputs, inputs]) {
            side.count.store(names.len() as u32, Relaxed);
            for (label, name) in side.labels.iter().zip(names) {
                let whole = |n: &usize| name.strip.is_char_boundary(*n);
                let length = (0..=name.strip.len().min(NAME)).rev().find(whole).unwrap_or(0);
                let text = name.strip.as_bytes()[..length].iter().copied().chain(std::iter::repeat(0));
                label.text.iter().zip(text).for_each(|(to, byte)| to.store(byte, Relaxed));
                label.number.store(name.number, Relaxed);
            }
        }
        shared.table.store(next, Release);
        Ok(())
    }

    /// Frees the places of programs that are gone.
    pub fn tidy(&self) {
        let places = &self.0.shared().places;
        for place in places {
            let owner = place.owner.load(Acquire);
            if owner != 0 && !runs(owner) {
                place.table.store(0, Release);
                let _ = place.owner.compare_exchange(owner, 0, AcqRel, Relaxed);
            }
        }
    }
    /// How many programs run with it.
    pub fn programs(&self) -> usize {
        self.0.shared().places.iter().filter(|p| p.table.load(Relaxed) != 0).count()
    }
    /// Times the sound of a program wasn't there in time.
    pub fn late(&self) -> u64 {
        self.0.shared().places.iter().map(|p| p.late.load(Relaxed)).sum()
    }

    /// The two ends for the engine, which must get both.
    pub fn ends(&self) -> (Box<dyn Supply>, Box<dyn Drain>) {
        (Box::new(FromPrograms(self.0.clone())), Box::new(ToPrograms(self.0.clone())))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.0.shared().server.store(0, Release);
    }
}

const PAIRS: usize = CHANNELS / 2;

struct FromPrograms(Arc<Memory>);

impl Supply for FromPrograms {
    fn pairs(&self) -> usize {
        PAIRS
    }
    fn fill(&mut self, pair: usize, out: &mut [Frame]) {
        out.fill([0.0; 2]);
        let shared = self.0.shared();
        let (clock, end) = (shared.clock.0.load(Relaxed), shared.clock.0.load(Relaxed) + out.len() as u64);
        let table = shared.table.load(Relaxed);
        for place in &shared.places {
            if place.table.load(Acquire) != table || place.from.0.load(Acquire) > clock {
                continue;
            }
            // what's late is counted when the block ends
            if place.written.0.load(Acquire) < end {
                continue;
            }
            for side in 0..2 {
                // the program is done with these
                unsafe { place.rings[2 * pair + side].read(clock, out.iter_mut().map(|f| |s| f[side] += s)) };
            }
        }
    }
}

struct ToPrograms(Arc<Memory>);

fn common(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { common(b, a % b) }
}

/// Counts what programs should have sent for a block.
fn note_late(shared: &Shared, clock: u64, frames: usize) {
    let table = shared.table.load(Relaxed);
    let runs = |p: &AtomicU32| p.load(Acquire) == table;
    for place in shared.places.iter().filter(|p| runs(&p.table)) {
        if place.from.0.load(Acquire) <= clock && place.written.0.load(Acquire) < clock + frames as u64 {
            place.late.fetch_add(1, Relaxed);
        }
    }
}

impl Drain for ToPrograms {
    fn pairs(&self) -> usize {
        PAIRS
    }
    fn send(&mut self, frames: &[Frame], _used: u32) {
        let shared = self.0.shared();
        let count = frames.len() / PAIRS;
        let clock = shared.clock.0.load(Relaxed);
        note_late(shared, clock, count);
        for side in 0..shared.sides[1].count.load(Relaxed).min(CHANNELS as u32) as usize {
            let samples = frames[side / 2..].iter().step_by(PAIRS).map(|f| f[side % 2]);
            // clients are done with what was here, or find out that they're too late
            unsafe { shared.rings[side].write(clock, samples) };
        }
        shared.block.fetch_max(count as u32, Relaxed);
        shared.unit.store(common(shared.unit.load(Relaxed), count as u32), Relaxed);
        shared.clock.0.store(clock + count as u64, Release);
        for (place, signal) in shared.places.iter().zip(&self.0.signals) {
            if place.table.load(Relaxed) != 0 {
                signal.raise();
            }
        }
    }
}

use crate::memory::{Memory, NAME, RING, Shared, runs};
use crate::server::Name;
use crate::{PERIODS, Result};
use std::sync::Arc;
use std::sync::atomic::{Ordering::*, fence};
use std::time::Duration;

/// What the mixer offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub version: u32,
    pub rate: u32,
    /// What programs play to
    pub outputs: Vec<Name>,
    /// What they record from
    pub inputs: Vec<Name>,
}

/// None if there is none yet, or it's being changed.
pub(crate) fn read(shared: &Shared) -> Option<Table> {
    let version = shared.table.load(Acquire);
    if version == 0 || version % 2 == 1 {
        return None;
    }
    let [outputs, inputs] = shared.sides.each_ref().map(|side| {
        let labels = side.labels.iter().take(side.count.load(Relaxed) as usize);
        let name = |label: &crate::memory::Label| {
            let text: [u8; NAME] = std::array::from_fn(|i| label.text[i].load(Relaxed));
            let text = text.split(|b| *b == 0).next().unwrap_or_default();
            Name { strip: String::from_utf8_lossy(text).into_owned(), number: label.number.load(Relaxed) }
        };
        labels.map(name).collect()
    });
    let table = Table { version, rate: shared.rate.load(Relaxed), outputs, inputs };
    fence(Acquire);
    (shared.table.load(Relaxed) == version).then_some(table)
}

/// A program's side. It has one of the places until it's dropped.
pub struct Client {
    memory: Arc<Memory>,
    place: usize,
    table: Table,
}

impl Client {
    pub fn new(memory: Arc<Memory>) -> Result<Self> {
        let shared = memory.shared();
        let server = shared.server.load(Acquire);
        if server == 0 || !runs(server) {
            return Err("Busmix isn't running: start it first".into());
        }
        let mut tries = 0;
        let table = loop {
            if let Some(table) = read(shared) {
                break table;
            }
            tries += 1;
            if tries > 100 {
                return Err("Busmix isn't ready yet".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        if table.outputs.is_empty() && table.inputs.is_empty() {
            return Err("Nothing in Busmix is for DAWs yet: add the source \"Output in DAWs\" to an input there".into());
        }
        let own = std::process::id();
        let place = shared.places.iter().position(|p| {
            let owner = p.owner.load(Acquire);
            (owner == 0 || !runs(owner)) && p.owner.compare_exchange(owner, own, AcqRel, Relaxed).is_ok()
        });
        let place = place.ok_or("Too many programs use Busmix at once")?;
        shared.places[place].table.store(0, Release);
        Ok(Self { memory, place, table })
    }
    pub fn table(&self) -> &Table {
        &self.table
    }
    /// Whether the mixer offers something else by now.
    pub fn is_outdated(&self) -> bool {
        self.memory.shared().table.load(Relaxed) != self.table.version
    }
    /// How far the mixer has got. While it's gone, this stands still.
    pub fn clock(&self) -> u64 {
        self.memory.shared().clock.0.load(Acquire)
    }
    /// The engine's largest block so far, or 0
    pub fn block(&self) -> usize {
        self.memory.shared().block.load(Relaxed) as usize
    }
    /// Waits until the mixer has more, or for so long.
    #[cfg(windows)]
    pub fn wait(&self, most: Duration) {
        if let Some(signal) = self.memory.signals.get(self.place) {
            signal.wait_for(most);
        }
    }

    /// The time from the start of a period until its sound is heard in the mixer: enough that the program has a whole
    /// period to work, whatever the engine's blocks are. It's never less than one each way, as with a real device: some
    /// programs count on that, and would put recordings too early. `spare` adds another for those that don't say when
    /// they're done.
    pub fn delay(&self, period: usize, spare: bool) -> u64 {
        let period = period as u64;
        let shared = self.memory.shared();
        let block = shared.block.load(Relaxed).max(1) as u64;
        let unit = shared.unit.load(Relaxed).max(1) as u64;
        let common = |mut a: u64, mut b: u64| {
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a
        };
        let least = period + block.max(period) - common(unit, period);
        least.max(2 * period) + if spare { period } else { 0 }
    }

    /// Starts to work in periods of this size.
    pub fn start(self: &Arc<Self>, period: usize, spare: bool) -> Result<Period> {
        if !PERIODS.contains(&period) {
            return Err(format!("a buffer can have {PERIODS:?} samples"));
        }
        let mut period =
            Period { client: self.clone(), size: period as u64, spare, at: 0, delay: 0, blocks: 0, settled: None };
        period.resume();
        Ok(period)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let place = &self.memory.shared().places[self.place];
        place.table.store(0, Release);
        place.owner.store(0, Release);
    }
}

/// Where a program is.
pub struct Period {
    client: Arc<Client>,
    size: u64,
    spare: bool,
    /// The start of the next period, on the mixer's clock
    at: u64,
    delay: u64,
    /// Which of the engine's blocks that's for, and when others are known well enough
    blocks: u32,
    settled: Option<u64>,
}

impl Period {
    fn place(&self) -> &crate::memory::Place {
        &self.client.memory.shared().places[self.client.place]
    }
    /// From here on, sound is there again.
    fn begin(&mut self) {
        let from = self.at + self.delay;
        // nothing counts until both are right
        self.place().table.store(0, Release);
        fence(SeqCst);
        self.place().from.0.store(from, Release);
        self.place().written.0.store(from, Release);
        self.place().table.store(self.client.table.version, Release);
    }
    /// Looks at the engine's blocks again a second after they've started to be others.
    fn follow_blocks(&mut self) {
        let blocks = self.client.memory.shared().blocks.load(Acquire);
        if std::mem::replace(&mut self.blocks, blocks) != blocks {
            self.settled = Some(self.client.clock() + self.client.table.rate as u64);
        }
    }
    /// Goes on from where the mixer is now, after either side stood still.
    pub fn resume(&mut self) {
        self.at = self.client.clock();
        self.follow_blocks();
        self.delay = self.client.delay(self.size as usize, self.spare);
        self.begin();
    }
    /// The program is silent until [`Period::resume`].
    pub fn pause(&mut self) {
        self.place().table.store(0, Release);
    }
    /// Frames until a program's sound is in the mixer
    pub fn delay(&self) -> u64 {
        self.delay
    }

    /// Frames the mixer has done since the start of the next period
    pub fn ahead(&self) -> u64 {
        self.client.clock() - self.at
    }
    /// Whether the mixer has all of the next period.
    pub fn is_due(&mut self) -> bool {
        let ahead = self.ahead();
        if ahead < self.size {
            return false;
        }
        // hopelessly late: the ring has something newer by now
        if ahead > (RING / 2) as u64 {
            self.place().late.fetch_add(1, Relaxed);
            self.resume();
            return false;
        }
        self.follow_blocks();
        let settled = self.settled.take_if(|at| self.client.clock() >= *at).is_some();
        // the engine's blocks got larger, or are smaller
        let delay = self.client.delay(self.size as usize, self.spare);
        if delay > self.delay || settled && delay != self.delay {
            self.delay = delay;
            self.begin();
        }
        true
    }
    /// Gives a channel of the next period to `to`, one function for each sample.
    pub fn read(&self, channel: usize, to: impl Iterator<Item = impl FnOnce(f32)>) {
        if let Some(ring) = self.client.memory.shared().rings.get(channel) {
            // the mixer is at least half a ring away
            unsafe { ring.read(self.at, to.take(self.size as usize)) };
        }
    }
    /// Sets what the program plays in this period. Channels it doesn't play must be written as well.
    pub fn write(&self, channel: usize, from: impl Iterator<Item = f32>) {
        if let Some(ring) = self.place().rings.get(channel) {
            // the engine reads it only after `finish`
            unsafe { ring.write(self.at + self.delay, from.take(self.size as usize)) };
        }
    }
    /// Everything is written: on to the next one.
    pub fn finish(&mut self) {
        self.at += self.size;
        self.place().written.0.store(self.at + self.delay, Release);
    }
}

impl Drop for Period {
    fn drop(&mut self) {
        self.pause();
    }
}

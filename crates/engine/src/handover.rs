//! Lets devices take turns at running the engine, without a pause for anyone.
//!
//! Every output has a [`Player`] with a link of its own. One of them leads: the engine runs in its callback, and it plays
//! what was just mixed. The others play from their links. A leader that steps down first goes over to its link, and the
//! next one goes on exactly where the engine stopped, so the others don't notice. Somebody else who has the time
//! ([`Conductor::stand_in`]) mixes whatever a leader that doesn't come should have.

use crate::master::Master;
use crate::{Engine, Frame, MAX_BLOCK, Receiver, State};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

/// How late a leader may be before somebody stands in. Links have room for a little more than that.
const PATIENCE_NS: u64 = 1_200_000;
/// What a stand-in makes at once while there is no leader yet.
const USUAL_SECONDS: f64 = 0.01;
/// After more than this the computer slept, and nobody wants what was missed.
const SLEPT_NS: u64 = 200_000_000;
/// How long going from a link to the engine takes, and back
const FADE_SECONDS: f32 = 0.015;
/// Nobody: the stand-in runs the engine
pub const NOBODY: u64 = 0;
/// A leader that should step down for nobody
const STAND_IN: u64 = u64::MAX;

/// Who runs the engine. Can be read and changed from any thread.
#[derive(Default)]
pub struct Baton {
    leader: AtomicU64,
    next: AtomicU64,
    /// The frames the next one's blocks will have
    expected: AtomicU32,
    /// The frames the stand-in's blocks should have from now on. 0 once it knows.
    usual: AtomicU32,
    /// What the blocks have now
    block: AtomicU32,
    /// Blocks that somebody else had to mix for a leader
    missed: AtomicU64,
}

impl Baton {
    pub fn leader(&self) -> u64 {
        self.leader.load(Acquire)
    }
    /// Who leads as soon as the one who does has stepped down
    pub fn next(&self) -> u64 {
        self.next.load(Acquire)
    }
    pub fn pass_to(&self, next: u64) {
        self.next.store(next, Release);
    }
    /// Lets the leader step down for nobody.
    pub fn release(&self) {
        if self.leader() != NOBODY {
            self.pass_to(STAND_IN);
        }
    }
    /// For when nothing plays yet: blocks as they'll be later spare links from having to change.
    pub fn start_with(&self, frames: u32) {
        self.usual.store(frames.clamp(1, MAX_BLOCK as u32), Release);
    }
    pub fn block(&self) -> u32 {
        self.block.load(Relaxed)
    }
    /// For a player that's gone.
    pub fn leave(&self, who: u64) {
        let _ = self.next.compare_exchange(who, NOBODY, AcqRel, Relaxed);
        let _ = self.leader.compare_exchange(who, NOBODY, AcqRel, Relaxed);
    }
    /// The engine's blocks will have so many frames: links make room for that, which takes a while.
    pub fn expect(&self, frames: u32) {
        self.expected.store(frames.min(MAX_BLOCK as u32), Release);
    }
    pub fn missed(&self) -> u64 {
        self.missed.load(Relaxed)
    }
}

/// What was mixed for a leader who didn't come, should it come after all
struct Kept {
    frames: Box<[Frame]>,
    pairs: usize,
    /// In frames
    length: usize,
}

impl Kept {
    fn drop_first(&mut self, frames: usize) {
        self.frames.copy_within(frames * self.pairs..self.length * self.pairs, 0);
        self.length -= frames;
    }
}

/// Runs the engine for whoever leads.
pub struct Conductor {
    engine: Engine,
    rate: f64,
    baton: Arc<Baton>,
    /// Until where the sound has been mixed: that was needed then
    at_ns: u64,
    /// The size of the leader's blocks
    block: usize,
    /// The leader's output and its pairs, once it has begun
    seat: Option<(u64, usize, usize)>,
    /// Its next block is the first whole one
    begins: bool,
    kept: Kept,
    /// What links were told about blocks
    expected: u32,
    /// Room for what nobody keeps
    spare: Box<[Frame]>,
}

impl Conductor {
    pub fn new(engine: Engine, rate: u32, baton: Arc<Baton>, now_ns: u64) -> Self {
        let room = |blocks: usize| -> Box<[Frame]> { vec![[0.0; 2]; MAX_BLOCK * crate::DEVICE_PAIRS * blocks].into() };
        Self {
            engine,
            rate: rate as f64,
            baton,
            at_ns: now_ns,
            block: (rate as f64 * USUAL_SECONDS) as usize,
            seat: None,
            begins: false,
            kept: Kept { frames: room(2), pairs: 1, length: 0 },
            expected: 0,
            spare: room(1),
        }
    }
    fn nanoseconds(&self, frames: usize) -> u64 {
        (frames as f64 / self.rate * 1e9) as u64
    }
    fn prepare(&mut self) {
        let expected = self.baton.expected.load(Acquire);
        if expected != self.expected {
            self.expected = expected;
            self.engine.make_room(expected);
        }
    }

    /// A new leader's first turn: mixes up to now, for the links.
    fn begin(&mut self, who: u64, output: usize, pairs: usize, now_ns: u64) {
        self.prepare();
        let missing = (now_ns.saturating_sub(self.at_ns) as f64 * self.rate / 1e9).round() as usize;
        let missing = missing.min(MAX_BLOCK);
        if missing > 0 {
            self.engine.render(None, &mut self.spare[..missing], 1, now_ns);
        }
        self.at_ns = self.at_ns.max(now_ns);
        self.seat = Some((who, output, pairs));
        (self.kept.pairs, self.kept.length, self.begins) = (pairs, 0, true);
    }

    /// A leader's block: what goes to its output.
    fn lead(&mut self, out: &mut [Frame], now_ns: u64) {
        let Some((_, output, pairs)) = self.seat else { return out.fill([0.0; 2]) };
        self.prepare();
        let wanted = out.len() / pairs;
        // one that was away for longer has missed those
        while wanted > 0 && self.kept.length >= 2 * wanted {
            self.kept.drop_first(wanted);
        }
        let ready = self.kept.length.min(wanted);
        out[..ready * pairs].copy_from_slice(&self.kept.frames[..ready * pairs]);
        self.kept.drop_first(ready);
        if ready < wanted {
            self.engine.render(Some(output), &mut out[ready * pairs..], pairs, now_ns);
            self.at_ns = now_ns;
        }
        self.block = wanted;
        self.baton.block.store(wanted as u32, Relaxed);
        if std::mem::take(&mut self.begins) {
            self.engine.forget_blocks(wanted as u32);
        }
    }

    /// Mixes what should be there by now, if nobody else did. Returns when to ask again.
    pub fn stand_in(&mut self, now_ns: u64) -> u64 {
        if self.baton.leader() == NOBODY {
            let next = self.baton.next.swap(NOBODY, AcqRel);
            if next != NOBODY && next != STAND_IN {
                self.baton.leader.store(next, Release);
            }
            let usual = self.baton.usual.swap(0, AcqRel);
            if usual != 0 {
                self.block = usual as usize;
                self.baton.block.store(usual, Relaxed);
                self.engine.forget_blocks(usual);
            }
        }
        self.prepare();
        let leader = self.baton.leader();
        let patience = if leader == NOBODY { 0 } else { PATIENCE_NS };
        let period = self.nanoseconds(self.block).max(1);
        if now_ns > self.at_ns + period + SLEPT_NS {
            self.at_ns = now_ns - period;
        }
        while now_ns >= self.at_ns + period + patience {
            // as if it had been there in time
            let at = self.at_ns + period;
            match self.seat.filter(|s| s.0 == leader) {
                Some((_, output, pairs)) => {
                    let (block, kept) = (self.block, &mut self.kept);
                    if kept.length + block > kept.frames.len() / pairs {
                        kept.length = 0;
                    }
                    let to = &mut kept.frames[kept.length * pairs..][..block * pairs];
                    self.engine.render(Some(output), to, pairs, at);
                    kept.length += block;
                    while kept.length > 2 * block {
                        kept.drop_first(block);
                    }
                    self.baton.missed.fetch_add(1, Relaxed);
                }
                None => self.engine.render(None, &mut self.spare[..self.block], 1, at),
            }
            self.at_ns = at;
        }
        self.at_ns + period + patience
    }

    /// The leader has gone over to its link.
    fn step_down(&mut self) {
        let next = self.baton.next.swap(NOBODY, AcqRel);
        self.baton.leader.store(if next == STAND_IN { NOBODY } else { next }, Release);
        (self.seat, self.kept.length) = (None, 0);
    }
}

/// What a device plays.
pub struct Player {
    who: u64,
    output: usize,
    pairs: usize,
    baton: Arc<Baton>,
    conductor: Arc<Mutex<Conductor>>,
    link: Receiver,
    master: Master,
    /// Straight from the engine
    straight: Box<[Frame]>,
    /// How much of what's played is that
    share: f32,
    step: f32,
}

/// Waits for somebody who stands in: that's over in a moment, and then there is something to play.
fn soon<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    let mut started = None;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        if started.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(1) {
            return None;
        }
        std::hint::spin_loop();
    }
}

impl Player {
    /// `who` is a number that only this one has, and never [`NOBODY`]. `link` gets what the engine sends to `output`.
    pub fn new(
        who: u64,
        output: usize,
        (engine_rate, device_rate): (u32, u32),
        link: Receiver,
        conductor: Arc<Mutex<Conductor>>,
        baton: Arc<Baton>,
    ) -> Self {
        let pairs = link.pairs();
        Self {
            who,
            output,
            pairs,
            baton,
            conductor,
            link,
            master: Master::new(engine_rate, device_rate, pairs),
            straight: vec![[0.0; 2]; MAX_BLOCK * pairs].into(),
            share: 0.0,
            step: 1.0 / (FADE_SECONDS * device_rate as f32),
        }
    }
    /// Frames of the engine's between a sample being mixed and leaving here while it leads
    pub fn delay(&self) -> usize {
        self.master.delay()
    }

    /// Fills a block that's needed at `now_ns`. The pairs of each frame come one after the other.
    pub fn play(&mut self, out: &mut [Frame], now_ns: u64) {
        for out in out.chunks_mut(MAX_BLOCK * self.pairs) {
            self.block(out, now_ns);
        }
    }
    fn block(&mut self, out: &mut [Frame], now_ns: u64) {
        if self.baton.leader() != self.who {
            self.share = 0.0;
            return self.link.pull(out, now_ns);
        }
        let Some(mut conductor) = soon(&self.conductor) else { return out.fill([0.0; 2]) };
        if conductor.seat.is_none_or(|s| s.0 != self.who) {
            conductor.begin(self.who, self.output, self.pairs, now_ns);
            drop(conductor);
            self.share = 0.0;
            return self.link.pull(out, now_ns);
        }
        let straight = &mut self.straight[..out.len()];
        self.master.render_with(straight, |out| conductor.lead(out, now_ns));
        let next = self.baton.next();
        let leaves = next != NOBODY && next != self.who;
        if self.share == 1.0 && !leaves {
            return out.copy_from_slice(straight);
        }
        self.link.pull(out, now_ns);
        if leaves && self.link.state() != State::Running {
            // it has to fill up first
            if self.share == 1.0 {
                out.copy_from_slice(straight);
            }
            return;
        }
        let (step, last) = if leaves { (-self.step, 0.0) } else { (self.step, 1.0) };
        for (out, straight) in out.chunks_mut(self.pairs).zip(straight.chunks(self.pairs)) {
            self.share = (self.share + step).clamp(0.0, 1.0);
            for (out, straight) in out.iter_mut().zip(straight) {
                *out = std::array::from_fn(|side| out[side] + (straight[side] - out[side]) * self.share);
            }
        }
        if leaves && self.share == last {
            conductor.step_down();
        }
    }
}

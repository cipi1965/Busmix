//! Both ends of a lane in one program, driven by hand.

use busmix_engine::{Frame, Insert, MAX_BLOCK};
use busmix_plugin_link::{Lane, Memory, Signal, Work, Worker};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

struct Negate;
impl Work for Negate {
    fn run(&mut self, audio: &mut [Frame], _: &AtomicU64) {
        audio.iter_mut().for_each(|f| *f = f.map(|s| -s));
    }
}

struct Rig {
    lane: Lane,
    worker: Worker,
    next: f32,
    memory: Arc<Memory>,
    signal: Arc<Signal>,
}

impl Rig {
    fn new(name: &str) -> Self {
        let name = |what| format!("/bm-{name}-{what}-{}", std::process::id());
        let create = Arc::new(Memory::create(&name("m")).unwrap());
        let open = Arc::new(Memory::open(&name("m")).unwrap());
        let signal = Arc::new(Signal::create(&name("s")).unwrap());
        let lane = Lane::new(create.clone(), 5, signal.clone(), 48_000);
        let worker = Worker::new(open, 5, Arc::new(Signal::open(&name("s")).unwrap()));
        Self { lane, worker, next: 1.0, memory: create, signal }
    }
    /// Counts up, and returns the first frame that came back and whether it jumped. All must follow each other.
    fn block(&mut self, frames: usize) -> (f32, bool) {
        let mut audio: Vec<Frame> = (0..frames).map(|i| [self.next + i as f32; 2]).collect();
        self.next += frames as f32;
        let jump = self.lane.run(&mut audio);
        let first = audio[0][0];
        // there may be silence before the very start
        let sound = &audio[audio.iter().take_while(|f| f[0] == 0.0).count()..];
        for (i, frame) in sound.iter().enumerate() {
            assert_eq!(*frame, [sound[0][0] + i as f32 * sound[0][0].signum(); 2], "{} and {i} more", sound[0][0]);
        }
        (first, jump)
    }
    fn work(&mut self) {
        let (sent, done, _) = self.memory.progress(5);
        if sent != done {
            self.worker.step(&mut Negate);
        }
    }
}

#[test]
fn the_sound_comes_back_a_block_later() {
    let mut r = Rig::new("a");
    assert_eq!(r.block(480), (0.0, true));
    r.work();
    assert_eq!(r.block(480), (-1.0, true));
    for n in 1..100 {
        r.work();
        assert_eq!(r.block(480), (-(n as f32) * 480.0 - 1.0, false));
    }
    assert_eq!(r.lane.stats().late.load(Relaxed), 0);
    assert_eq!(r.lane.stats().delay.load(Relaxed), 480);
}

#[test]
fn what_is_late_is_heard_as_it_was() {
    let mut r = Rig::new("b");
    r.block(100);
    r.work();
    assert_eq!(r.block(100), (-1.0, true));
    // the other side stops for so long that its place is full
    for n in 1..400 {
        assert_eq!(r.block(100), (100.0 * n as f32 + 1.0, n == 1));
    }
    assert_eq!(r.lane.stats().late.load(Relaxed), 1);
    // and catches up
    r.work();
    let (first, _) = r.block(100);
    assert_eq!(first, 40_001.0, "what's missing isn't made up for");
    r.work();
    assert_eq!(r.block(100), (-40_101.0, true));
    r.work();
    assert_eq!(r.block(100), (-40_201.0, false));
}

#[test]
fn blocks_can_change_their_size() {
    let mut r = Rig::new("c");
    let mut last = 0.0;
    for (n, frames) in [441, 442, 441, 441, 442, 128, 128, MAX_BLOCK, 64, 480].into_iter().enumerate() {
        r.block(frames);
        r.work();
        last = n as f32;
    }
    assert_eq!(last, 9.0);
    assert_eq!(r.lane.stats().delay.load(Relaxed), MAX_BLOCK as u32);
    // the large one is forgotten after a while
    for _ in 0..5 * 48_000 / 100 {
        r.block(100);
        r.work();
    }
    assert_eq!(r.lane.stats().delay.load(Relaxed), 100);
    let at = r.next;
    assert_eq!(r.block(100), (-(at - 100.0), false));
    assert_eq!(r.lane.stats().late.load(Relaxed), 0);
}

#[test]
fn after_a_reset_nothing_old_is_heard() {
    let mut r = Rig::new("d");
    r.block(100);
    r.work();
    r.block(100);
    r.work();
    r.lane.reset();
    assert_eq!(r.block(100).0, 0.0);
    r.work();
    assert_eq!(r.block(100), (-201.0, true));
}

#[test]
fn another_mixer_end_goes_on_where_the_last_stopped() {
    let mut r = Rig::new("e");
    r.block(480);
    r.work();
    r.block(480);
    r.work();
    r.lane = Lane::new(r.memory.clone(), 5, r.signal.clone(), 48_000);
    assert_eq!(r.block(480).0, 0.0);
    r.work();
    assert_eq!(r.block(480), (-961.0, true));
}

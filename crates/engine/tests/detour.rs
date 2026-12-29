//! Strips whose sound goes out of the mixer and back.

use busmix_engine::*;
use std::collections::VecDeque;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

const RATE: u32 = 48_000;
const BLOCK: usize = 128;

/// Something outside with two pairs. What goes out in the second comes back in it later, at half the level.
#[derive(Clone)]
struct Outside(Arc<Mutex<VecDeque<Frame>>>, Arc<Mutex<Vec<Frame>>>);
impl Outside {
    /// `frames` are on their way at the start of a block
    fn new(frames: usize) -> Self {
        Self(Arc::new(Mutex::new(vec![[0.0; 2]; frames].into())), Arc::default())
    }
}
impl Supply for Outside {
    fn pairs(&self) -> usize {
        2
    }
    fn fill(&mut self, pair: usize, out: &mut [Frame]) {
        assert_eq!(pair, 1, "the other isn't used");
        let mut way = self.0.lock().unwrap();
        out.iter_mut().for_each(|f| *f = way.pop_front().unwrap_or_default());
    }
}
impl Drain for Outside {
    fn pairs(&self) -> usize {
        2
    }
    fn send(&mut self, frames: &[Frame], used: u32) {
        assert!(used == 0b10 || used == 0, "{used:b}");
        self.0.lock().unwrap().extend(frames.chunks(2).map(|f| f[1].map(|s| s * 0.5)));
        self.1.lock().unwrap().extend(frames.chunks(2).map(|f| f[1]));
    }
}

/// A constant level
struct Steady(f32);
impl Supply for Steady {
    fn pairs(&self) -> usize {
        1
    }
    fn fill(&mut self, _: usize, out: &mut [Frame]) {
        out.fill([self.0; 2]);
    }
}

struct Rig {
    engine: Engine,
    patch: Patch,
    controls: Arc<Controls>,
    outside: Outside,
}

/// An input in a bus. One of both goes through `outside`.
fn rig(strip: usize, frames: usize) -> Rig {
    let controls = Arc::new(Controls::default());
    controls.open_bus(0);
    let (engine, mut patch) = engine(RATE, controls.clone());
    let both = Tap::to_device(2, &[0, 1]);
    patch.supply(0, Box::new(Steady(0.4))).unwrap();
    patch.source(0, Some((0, 0, Tap::from_device(&[0, 1], 2)))).unwrap();
    patch.bus(0, Some((0, both))).unwrap();
    let outside = Outside::new(frames);
    // the last ones there are
    patch.supply(FEEDS - 1, Box::new(outside.clone())).unwrap();
    patch.drain(OUTPUTS - 1, Box::new(outside.clone())).unwrap();
    patch.detour_out(strip, Some((OUTPUTS - 1, Tap::to_device(2, &[2, 3])))).unwrap();
    patch.detour_back(strip, Some((FEEDS - 1, Tap::from_device(&[2, 3], 2)))).unwrap();
    controls.inputs[0].route(0, true);
    let mut rig = Rig { engine, patch, controls, outside };
    rig.detour(strip).set_returns(true);
    rig.run(1);
    rig
}

impl Rig {
    fn detour(&self, strip: usize) -> &Detour {
        if strip < INPUTS { &self.controls.inputs[strip].detour } else { &self.controls.buses[strip - INPUTS].detour }
    }
    fn run(&mut self, blocks: usize) -> Vec<f32> {
        let mut out = vec![[0.0; 2]; BLOCK * blocks];
        out.chunks_mut(BLOCK).for_each(|out| self.engine.render(Some(0), out, 1, 0));
        out.iter().map(|f| f[0]).collect()
    }
    #[track_caller]
    fn settles(&mut self, level: f32) {
        let last = *self.run(60).last().unwrap();
        assert!((last - level).abs() < 1e-3, "{last} instead of {level}");
    }
}

#[test]
fn the_sound_goes_out_and_comes_back() {
    for strip in [0, INPUTS] {
        let mut r = rig(strip, 200);
        r.settles(0.2);
        assert_eq!(r.outside.1.lock().unwrap().last(), Some(&[0.4; 2]));
        r.detour(strip).take_levels();
        r.run(1);
        assert_eq!(r.detour(strip).take_levels(), [0.4, 0.2]);
        r.detour(strip).send.set_db(-6.0206);
        r.settles(0.1);
        r.detour(strip).back.set_db(6.0206);
        r.settles(0.2);
        // the fader comes after it
        r.controls.inputs[0].level.set_db(-6.0206);
        r.settles(0.1);
        r.controls.inputs[0].level.set_db(0.0);
        // to compare, it still goes out
        r.detour(strip).on.store(false, Relaxed);
        r.settles(0.4);
        assert!((r.outside.1.lock().unwrap().last().unwrap()[0] - 0.2).abs() < 1e-3);
    }
}

trait Levels {
    fn take_levels(&self) -> [f32; 2];
}
impl Levels for Detour {
    fn take_levels(&self) -> [f32; 2] {
        [self.send.take_peaks()[0], self.back.take_peaks()[0]]
    }
}

#[test]
fn without_a_way_back_there_is_the_own_sound_or_none() {
    let mut r = rig(0, 0);
    r.settles(0.2);
    let missing: [fn(&mut Patch); 2] = [|p| p.detour_back(0, None).unwrap(), |p| p.feed(FEEDS - 1, None).unwrap()];
    for gone in missing {
        gone(&mut r.patch);
        r.settles(0.4);
        r.detour(0).silent.store(true, Relaxed);
        r.settles(0.0);
        // switched off, or if nothing should come back, it's as if there were none
        r.detour(0).on.store(false, Relaxed);
        r.settles(0.4);
        r.detour(0).on.store(true, Relaxed);
        r.detour(0).set_returns(false);
        r.settles(0.4);
        r.detour(0).set_returns(true);
        r.detour(0).silent.store(false, Relaxed);
        r.patch.supply(FEEDS - 1, Box::new(r.outside.clone())).unwrap();
        r.patch.detour_back(0, Some((FEEDS - 1, Tap::from_device(&[2, 3], 2)))).unwrap();
        r.settles(0.2);
    }
    // with more channels it rests
    r.controls.inputs[0].width.set(4);
    r.settles(0.4);
    r.controls.inputs[0].width.set(2);
    r.settles(0.2);
}

#[test]
fn a_strip_that_ends_sends_nothing_more() {
    for strip in [0, INPUTS] {
        let mut r = rig(strip, 0);
        r.settles(0.2);
        if strip == 0 {
            r.patch.source(0, None).unwrap()
        } else {
            r.controls.close_bus(0)
        }
        r.run(2);
        assert_eq!(r.outside.1.lock().unwrap().last(), Some(&[0.0; 2]));
    }
}

#[test]
fn nothing_clicks() {
    let mut r = rig(0, 100);
    r.settles(0.2);
    let mut all = r.run(1);
    for i in 0..12 {
        match i {
            0 | 1 => r.detour(0).on.store(i == 1, Relaxed),
            2 => r.detour(0).back.set_db(-20.0),
            3 => r.detour(0).back.set_db(0.0),
            4 => r.patch.detour_back(0, None).unwrap(),
            5 | 6 => r.detour(0).silent.store(i == 5, Relaxed),
            7 => r.patch.detour_back(0, Some((FEEDS - 1, Tap::from_device(&[2, 3], 2)))).unwrap(),
            8 => r.patch.feed(FEEDS - 1, None).unwrap(),
            9 => r.patch.supply(FEEDS - 1, Box::new(r.outside.clone())).unwrap(),
            10 => r.detour(0).send.set_db(-20.0),
            _ => r.detour(0).send.set_db(0.0),
        }
        all.extend(r.run(20));
    }
    let most = all.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
    assert!(most < 0.01, "a jump by {most}");
}

#[test]
fn the_delay_is_measured() {
    let way = |r: &Rig| r.detour(0).delay();
    // what's played at the end of a block can't come back before the next
    for frames in [0, 1, 777, 9600] {
        let mut r = rig(0, frames);
        r.run(100);
        r.settles(0.2);
        assert_eq!(way(&r), Delay::Unknown);
        r.detour(0).measure();
        r.run(1);
        assert_eq!(way(&r), Delay::Measuring);
        r.run(RATE as usize / BLOCK);
        let Delay::Frames(found) = way(&r) else { panic!("{:?}", way(&r)) };
        let real = frames.max(BLOCK) as u32;
        assert!(found.abs_diff(real) <= 1, "{found} instead of {real}");
        r.settles(0.2);
        r.detour(0).forget_delay();
        assert_eq!(way(&r), Delay::Unknown);
    }
    // too quiet to be heard, and not there at all
    let mut r = rig(0, 0);
    r.detour(0).send.set_db(-60.0);
    r.detour(0).measure();
    r.run(2 * RATE as usize / BLOCK);
    assert_eq!(way(&r), Delay::Lost);
    r.patch.detour_back(0, None).unwrap();
    r.detour(0).measure();
    r.run(1);
    assert_eq!(way(&r), Delay::Lost);
    r.patch.source(0, None).unwrap();
    r.detour(0).measure();
    r.run(1);
    assert_eq!(way(&r), Delay::Lost);
}

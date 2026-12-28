use busmix_engine::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// Counts what each thread allocates and frees.
struct Counting;
thread_local!(static USES: Cell<u64> = const { Cell::new(0) });
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let _ = USES.try_with(|u| u.set(u.get() + 1));
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let _ = USES.try_with(|u| u.set(u.get() + 1));
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

const BLOCK: usize = 480;
const RATE: u32 = 48_000;

/// An engine whose inputs each send a constant level, driven by a simulated clock.
struct Rig {
    engine: Engine,
    patch: Patch,
    controls: Arc<Controls>,
    inputs: Vec<(Sender, f32)>,
    blocks: u64,
}

impl Rig {
    fn new(levels: &[f32]) -> Self {
        let controls = Arc::new(Controls::default());
        let (engine, patch) = engine(RATE, controls.clone());
        let mut rig = Self {
            engine,
            patch,
            controls,
            inputs: vec![],
            blocks: 0,
        };
        for (i, &level) in levels.iter().enumerate() {
            let (tx, rx) = link(RATE, RATE);
            rig.patch.input(i, Some(rx)).unwrap();
            rig.inputs.push((tx, level));
        }
        rig
    }
    fn run(&mut self, blocks: usize, master: Option<usize>) -> Vec<Frame> {
        let mut out = vec![[9.0; 2]; BLOCK];
        let mut all = vec![];
        for _ in 0..blocks {
            self.blocks += 1;
            let now = self.blocks * 10_000_000;
            for (tx, level) in &mut self.inputs {
                tx.push(std::iter::repeat_n([*level, -*level], BLOCK), now);
            }
            self.engine.render(master, &mut out, now);
            all.extend(&out);
        }
        all
    }
    fn settled(&mut self, bus: usize) -> Frame {
        *self.run(30, Some(bus)).last().unwrap()
    }
}

fn near(a: Frame, b: f32) {
    assert!(
        (a[0] - b).abs() < 1e-3 && (a[1] + b).abs() < 1e-3,
        "{a:?} instead of {b}"
    );
}

#[test]
fn routes_sum_into_buses() {
    let mut r = Rig::new(&[0.1, 0.2, 0.4]);
    near(r.settled(0), 0.0);
    r.controls.inputs[0].route(0, true);
    r.controls.inputs[1].route(0, true);
    r.controls.inputs[2].route(7, true);
    near(r.settled(0), 0.3);
    near(r.settled(7), 0.4);
    near(r.settled(3), 0.0);
    r.controls.inputs[0].route(0, false);
    near(r.settled(0), 0.2);
}

#[test]
fn faders_mute_and_solo() {
    let mut r = Rig::new(&[0.1, 0.2]);
    let c = r.controls.clone();
    c.inputs.iter().take(2).for_each(|s| s.route(0, true));
    c.inputs[0].level.set_db(-6.0206);
    near(r.settled(0), 0.25);
    c.inputs[1].level.mute.store(true, Relaxed);
    near(r.settled(0), 0.05);
    c.inputs[1].level.mute.store(false, Relaxed);
    c.inputs[1].solo.store(true, Relaxed);
    near(r.settled(0), 0.2);
    c.buses[0].level.set_db(6.0206);
    near(r.settled(0), 0.4);
    c.buses[0].level.set_db(f32::NAN);
    near(r.settled(0), 0.0);
}

#[test]
fn changes_never_click() {
    let mut r = Rig::new(&[0.5]);
    r.controls.inputs[0].route(0, true);
    r.settled(0);
    r.controls.inputs[0].level.mute.store(true, Relaxed);
    let out = r.run(10, Some(0));
    let largest = out
        .windows(2)
        .map(|w| (w[0][0] - w[1][0]).abs())
        .fold(0.0, f32::max);
    assert!(largest < 0.003, "a step of {largest}");
    near(*out.last().unwrap(), 0.0);
}

#[test]
fn meters_show_peaks_once() {
    let mut r = Rig::new(&[0.5]);
    r.controls.inputs[0].route(2, true);
    r.settled(2);
    near(
        r.controls.inputs[0]
            .level
            .take_peaks()
            .map(|p| p)
            .into_iter()
            .enumerate()
            .fold([0.0; 2], |mut a, (i, p)| {
                a[i] = if i == 0 { p } else { -p };
                a
            }),
        0.5,
    );
    assert!(r.controls.buses[2].level.take_peaks()[0] > 0.49);
    assert_eq!(r.controls.buses[2].level.take_peaks(), [0.0; 2]);
}

#[test]
fn bad_samples_are_silenced() {
    let mut r = Rig::new(&[f32::NAN, f32::INFINITY, 0.25]);
    r.controls
        .inputs
        .iter()
        .take(3)
        .for_each(|s| s.route(0, true));
    near(r.settled(0), 0.25);
}

#[test]
fn a_bus_feeds_another_device_and_no_master_is_needed() {
    let mut r = Rig::new(&[0.3]);
    r.controls.inputs[0].route(5, true);
    let (tx, mut rx) = link(RATE, RATE);
    r.patch.bus(5, Some(tx)).unwrap();
    let mut out = [[0.0; 2]; BLOCK];
    for _ in 0..40 {
        assert!(r.run(1, None).iter().all(|f| *f == [0.0; 2]));
        rx.pull(&mut out, r.blocks * 10_000_000 + 3_000_000);
    }
    near(out[BLOCK - 1], 0.3);
}

#[test]
fn unplugging_goes_silent_and_hands_the_link_back() {
    let mut r = Rig::new(&[0.3]);
    r.controls.inputs[0].route(0, true);
    near(r.settled(0), 0.3);
    r.patch.input(0, None).unwrap();
    near(r.settled(0), 0.0);
    assert!(r.patch.collect().is_some());
    assert_eq!(r.patch.input(INPUTS, None), Err(PatchError::NoSuchSlot));
    assert_eq!(
        (0..200).filter_map(|_| r.patch.input(0, None).err()).next(),
        Some(PatchError::Busy)
    );
}

#[test]
fn the_audio_thread_never_allocates() {
    let mut r = Rig::new(&[0.1; INPUTS]);
    r.controls
        .inputs
        .iter()
        .for_each(|s| (0..BUSES).for_each(|b| s.route(b, true)));
    let mut receivers = vec![];
    for b in 1..BUSES {
        let (tx, rx) = link(RATE, 44_100);
        r.patch.bus(b, Some(tx)).unwrap();
        receivers.push(rx);
    }
    let mut out = vec![[0.0; 2]; BLOCK];
    let mut pulled = vec![[0.0; 2]; 441];
    let before = USES.get();
    for n in 1..200u64 {
        let now = n * 10_000_000;
        for (tx, level) in &mut r.inputs {
            // stop for a while in the middle, so running dry is covered too
            if !(80..120).contains(&n) {
                tx.push(std::iter::repeat_n([*level; 2], BLOCK), now);
            }
        }
        r.engine.render(Some(0), &mut out, now);
        receivers
            .iter_mut()
            .for_each(|rx| rx.pull(&mut pulled, now + 1_000_000));
    }
    assert_eq!(USES.get(), before);
}

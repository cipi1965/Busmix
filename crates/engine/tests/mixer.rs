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

/// Connects a source that has a feed of its own.
fn source(patch: &mut Patch, index: usize, to: Option<(usize, Receiver)>) -> Result<(), PatchError> {
    let (input, rx) = to.unzip();
    patch.feed(index.min(FEEDS - 1), rx)?;
    patch.source(index, input.map(|input| (input, index, Tap::from_device(&[0, 1], 2))))
}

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
        (0..8).for_each(|b| controls.open_bus(b));
        let (engine, patch) = engine(RATE, controls.clone());
        let mut rig = Self { engine, patch, controls, inputs: vec![], blocks: 0 };
        for (i, &level) in levels.iter().enumerate() {
            let (tx, rx) = link(RATE, RATE);
            source(&mut rig.patch, i, Some((i, rx))).unwrap();
            let first = Tap::to_device(2, &[0, 1]);
            (0..8).for_each(|b| rig.patch.bus(b, Some((b, first))).unwrap());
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
            self.engine.render(master, &mut out, 1, now);
            all.extend(&out);
        }
        all
    }
    fn settled(&mut self, bus: usize) -> Frame {
        *self.run(30, Some(bus)).last().unwrap()
    }
}

fn near(a: Frame, b: f32) {
    assert!((a[0] - b).abs() < 1e-3 && (a[1] + b).abs() < 1e-3, "{a:?} instead of {b}");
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
fn sources_are_mixed_into_one_input() {
    let mut r = Rig::new(&[0.1, 0.2]);
    let (tx, rx) = link(RATE, RATE);
    source(&mut r.patch, 100, Some((0, rx))).unwrap();
    r.inputs.push((tx, 0.4));
    r.controls.inputs[0].route(0, true);
    near(r.settled(0), 0.5);
    r.controls.sources[100].set_db(-6.0206);
    near(r.settled(0), 0.3);
    r.controls.sources[0].mute.store(true, Relaxed);
    near(r.settled(0), 0.2);
    r.controls.inputs[0].level.set_db(-6.0206);
    near(r.settled(0), 0.1);
    // moved to another input
    let (tx, rx) = link(RATE, RATE);
    source(&mut r.patch, 100, Some((1, rx))).unwrap();
    r.inputs[2].0 = tx;
    r.controls.inputs[1].route(1, true);
    near(r.settled(0), 0.0);
    near(r.settled(1), 0.4);
}

#[test]
fn faders_go_up_as_far_as_chosen() {
    let mut r = Rig::new(&[0.01]);
    let c = r.controls.clone();
    c.inputs[0].route(0, true);
    c.inputs[0].level.set_db(40.0);
    assert!((c.inputs[0].level.db() - 12.0).abs() < 0.001 && c.most() == 12.0);
    c.set_most(36.0);
    assert!((c.inputs[0].level.db() - 12.0).abs() < 0.001, "a level stays");
    c.inputs[0].level.set_db(30.0);
    c.buses[0].level.set_db(3.0);
    c.buses[0].level.set_db(0.0);
    near(r.settled(0), 0.3162);
    // a strip that's used again has the same maximum
    c.inputs[1].reset();
    c.inputs[1].level.set_db(40.0);
    c.sources[9].set_db(40.0);
    assert!((c.inputs[1].level.db() - 36.0).abs() < 0.001 && (c.sources[9].db() - 12.0).abs() < 0.001);
    // those above a lower one come down to it, and others stay
    c.inputs[1].level.set_db(-20.0);
    c.set_most(6.0);
    near(r.settled(0), 0.02);
    assert!((c.inputs[1].level.db() + 20.0).abs() < 0.001);
}

#[test]
fn buses_go_to_buses() {
    let mut r = Rig::new(&[0.1, 0.2]);
    let c = r.controls.clone();
    // against their order: 6 to 3 to 0, and 6 straight to 0
    c.inputs[0].route(6, true);
    c.inputs[1].route(3, true);
    assert!(c.send_bus(6, 3, true) && c.send_bus(3, 0, true) && c.send_bus(6, 0, true));
    near(r.settled(3), 0.3);
    near(r.settled(0), 0.4);
    c.buses[3].level.set_db(-6.0206);
    near(r.settled(0), 0.25);
    c.buses[6].level.mute.store(true, Relaxed);
    near(r.settled(0), 0.1);
    c.buses[6].level.mute.store(false, Relaxed);
    c.close_bus(3);
    near(r.settled(0), 0.1);
    assert!(!c.is_open(3) && !c.buses[6].routed(3) && !c.inputs[1].routed(3));
    // used again: it starts empty
    c.open_bus(3);
    near(r.settled(3), 0.0);
}

#[test]
fn routes_have_levels() {
    let mut r = Rig::new(&[0.4]);
    let c = r.controls.clone();
    c.inputs[0].route(0, true);
    c.inputs[0].route(1, true);
    assert!(c.send_bus(1, 2, true));
    c.inputs[0].routes.set_db(1, -6.0206);
    near(r.settled(1), 0.2);
    near(r.settled(0), 0.4);
    c.buses[1].routes.set_db(2, -6.0206);
    near(r.settled(2), 0.1);
    near(r.settled(1), 0.2);
    // together with the fader
    c.inputs[0].level.set_db(-6.0206);
    near(r.settled(1), 0.1);
    c.inputs[0].level.set_db(0.0);
    // never louder, and without a jump from one sample to the next
    c.inputs[0].routes.set_db(1, 20.0);
    assert_eq!(c.inputs[0].routes.db(1), 0.0);
    let rise = r.run(30, Some(1));
    near(*rise.last().unwrap(), 0.4);
    assert!(rise.windows(2).all(|w| (w[1][0] - w[0][0]).abs() < 0.002));
    for silent in [Level::MIN_DB, f32::NAN] {
        c.inputs[0].routes.set_db(1, silent);
        near(r.settled(1), 0.0);
    }
    // off, it keeps its level; something new in its place doesn't have it
    c.inputs[0].routes.set_db(1, -20.0);
    c.inputs[0].route(1, false);
    near(r.settled(1), 0.0);
    c.inputs[0].route(1, true);
    near(r.settled(1), 0.04);
    c.close_bus(1);
    c.open_bus(1);
    assert_eq!((c.inputs[0].routes.db(1), c.buses[1].routes.db(2)), (0.0, 0.0));
    c.inputs[0].routes.set_db(0, -20.0);
    c.inputs[0].reset();
    assert_eq!(c.inputs[0].routes.db(0), 0.0);
}

#[test]
fn loops_are_refused_and_turning_around_never_howls() {
    let mut r = Rig::new(&[0.1]);
    let c = r.controls.clone();
    c.inputs[0].route(0, true);
    assert!(!c.send_bus(4, 4, true));
    assert!(c.send_bus(0, 1, true) && c.send_bus(1, 2, true));
    assert!(!c.send_bus(2, 0, true) && !c.send_bus(1, 0, true) && !c.buses[2].routed(0));
    assert!(c.send_bus(0, 2, true), "two ways to one bus are no loop");
    c.send_bus(0, 2, false);
    near(r.settled(2), 0.1);
    // faster than the fades
    c.inputs[0].route(1, true);
    for n in 0..40 {
        let (from, to) = if n % 2 == 0 { (1, 0) } else { (0, 1) };
        assert!(c.send_bus(to, from, false) && c.send_bus(from, to, true));
        let loudest = r.run(1, Some(n % 2)).iter().map(|f| f[0].abs()).fold(0.0, f32::max);
        assert!(loudest < 0.21, "{loudest}");
    }
    // the last one was 0 to 1
    near(r.settled(1), 0.2);
    near(r.settled(0), 0.1);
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
    let largest = out.windows(2).map(|w| (w[0][0] - w[1][0]).abs()).fold(0.0, f32::max);
    assert!(largest < 0.003, "a step of {largest}");
    near(*out.last().unwrap(), 0.0);
}

#[test]
fn meters_show_peaks_once() {
    let mut r = Rig::new(&[0.5]);
    r.controls.inputs[0].route(2, true);
    r.settled(2);
    let peaks = r.controls.inputs[0].level.take_peaks();
    assert!(peaks[..2].iter().all(|p| (p - 0.5).abs() < 1e-3) && peaks[2..] == [0.0; 6], "{peaks:?}");
    assert!(r.controls.buses[2].level.take_peaks()[0] > 0.49);
    assert_eq!(r.controls.buses[2].level.take_peaks(), [0.0; CHANNELS]);
    assert!(r.controls.buses[2].level.take_remote_peaks()[0] > 0.49, "the other reader's are still there");
    assert_eq!(r.controls.buses[2].level.take_remote_peaks(), [0.0; CHANNELS]);
}

#[test]
fn bad_samples_are_silenced() {
    let mut r = Rig::new(&[f32::NAN, f32::INFINITY, 0.25]);
    r.controls.inputs.iter().take(3).for_each(|s| s.route(0, true));
    near(r.settled(0), 0.25);
}

#[test]
fn a_bus_feeds_another_device_and_no_master_is_needed() {
    let mut r = Rig::new(&[0.3]);
    r.controls.inputs[0].route(5, true);
    let (tx, mut rx) = link(RATE, RATE);
    r.patch.output(5, Some(tx)).unwrap();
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
    r.patch.feed(0, None).unwrap();
    near(r.settled(0), 0.0);
    assert!(r.patch.collect().is_some());
    assert_eq!(r.patch.source(SOURCES, None), Err(PatchError::NoSuchSlot));
    assert_eq!((0..5000).filter_map(|_| r.patch.source(0, None).err()).next(), Some(PatchError::Busy));
}

#[test]
fn effects_come_before_the_fader() {
    let mut r = Rig::new(&[0.5, 0.5]);
    r.controls.inputs[0].route(0, true);
    r.controls.inputs[1].route(1, true);
    let controls = r.controls.clone();
    let c = &controls.inputs[0].effects.compressor;
    c.threshold.set(-20.0);
    c.ratio.set(2.0);
    c.on.store(true, Relaxed);
    // 0.5 is -6.02 dB, 13.98 above the threshold: half of that goes
    let expected = 10f32.powf(-13.01 / 20.0);
    near(r.run(150, Some(0)).last().copied().unwrap(), expected);
    assert!((c.take_reduction() - 6.99).abs() < 0.05);
    assert!((r.controls.inputs[0].effects.take_peak() - 0.5).abs() < 1e-3, "before the effects");
    // the fader changes the level, not what the compressor does
    r.controls.inputs[0].level.set_db(-6.0);
    near(r.run(150, Some(0)).last().copied().unwrap(), expected * 10f32.powf(-0.3));
    // others stay as they are, and so does this one once it's used for something new
    near(r.settled(1), 0.5);
    r.controls.inputs[0].reset();
    r.controls.inputs[0].route(0, true);
    near(r.run(150, Some(0)).last().copied().unwrap(), 0.5);
}

#[test]
fn a_bus_without_noise_leaves_it_in_the_others() {
    let mut r = Rig::new(&[0.0]);
    (0..2).for_each(|b| r.controls.inputs[0].route(b, true));
    r.controls.buses[0].effects.noise.on.store(true, Relaxed);
    r.controls.buses[0].effects.noise.amount.set(60.0);
    let mut state = 1u32;
    let mut hiss = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        [(state as f32 / u32::MAX as f32 - 0.5) * 0.002; 2]
    };
    let mut out = vec![[0.0; 2]; BLOCK];
    let mut peaks = [[0f32; 2]; 2];
    // it takes a moment to know what's noise, and longer for a loud one without a voice
    for n in 1..=300 {
        r.inputs[0].0.push((0..BLOCK).map(|_| hiss()), n * 10_000_000);
        r.engine.render(Some(1), &mut out, 1, n * 10_000_000);
        for (peak, bus) in peaks.iter_mut().zip(&r.controls.buses) {
            let now = bus.level.take_peaks();
            if n > 200 {
                *peak = [peak[0].max(now[0]), peak[1].max(now[1])];
            }
        }
    }
    let [clean, noisy] = peaks;
    assert!(noisy.iter().all(|p| *p > 0.0009), "{noisy:?}");
    assert!(clean.iter().all(|p| *p < 0.0001), "{clean:?}");
}

#[test]
fn the_audio_thread_never_allocates() {
    let mut r = Rig::new(&[0.1; INPUTS]);
    (0..BUSES).for_each(|b| r.controls.open_bus(b));
    (0..INPUTS).for_each(|i| r.controls.inputs[i].width.set([1, 2, 4, 6, 8][i % 5]));
    (0..BUSES).for_each(|b| r.controls.buses[b].width.set(2 + b / 2 % 4 * 2));
    // each bus to all after it, the most there can be without a loop
    (0..BUSES).for_each(|b| (b + 1..BUSES).for_each(|to| assert!(r.controls.send_bus(b, to, true))));
    r.controls.inputs.iter().for_each(|s| (0..BUSES).for_each(|b| s.route(b, true)));
    let controls = r.controls.clone();
    let effects = |on: bool| {
        let duck = |ducking: &Ducking| {
            ducking.on.store(on, Relaxed);
            ducking.listens.store(u64::MAX, Relaxed);
        };
        // one of each width: it does the same for all, and takes long in a test
        controls.inputs[..4].iter().for_each(|s| s.effects.noise.on.store(on, Relaxed));
        controls.buses[..8].iter().step_by(2).for_each(|b| b.effects.noise.on.store(on, Relaxed));
        for Effects { gate, equalizer, compressor, ducking, .. } in controls.inputs.iter().map(|s| &s.effects) {
            duck(ducking);
            [&gate.on, &equalizer.on, &equalizer.cutting, &compressor.on].iter().for_each(|s| s.store(on, Relaxed));
            equalizer.high_gain.set(6.0);
        }
        for Effects { equalizer, compressor, ducking, limiter, .. } in controls.buses.iter().map(|b| &b.effects) {
            duck(ducking);
            [&equalizer.on, &compressor.on, &limiter.on].iter().for_each(|s| s.store(on, Relaxed));
            equalizer.high_gain.set(6.0);
        }
    };
    effects(true);
    // buses that inputs go down in, and others that they don't
    controls.inputs.iter().skip(10).for_each(|s| {
        s.effects.ducking.everywhere.store(false, Relaxed);
        s.effects.ducking.only.store(0xff00, Relaxed);
    });
    controls.inputs.iter().for_each(|s| s.loudness.set_on(true));
    for (b, bus) in controls.buses.iter().enumerate() {
        bus.loudness.set_on(true);
        bus.lag.on.store(true, Relaxed);
        bus.lag.channels[b % 8].set(20.0);
        r.patch.line(b, Some(Box::new(Line::new(RATE)))).unwrap();
    }
    let mut receivers = vec![];
    for b in 1..BUSES {
        let (tx, rx) = link(RATE, 44_100);
        r.patch.output(b, Some(tx)).unwrap();
        r.patch.bus(b, Some((b, Tap::to_device(2 + b / 2 % 4 * 2, &[0, 1])))).unwrap();
        receivers.push(rx);
    }
    // everything out by the first output, and back from the first feed
    for strip in 0..STRIPS {
        r.patch.detour_out(strip, Some((1, Tap::to_device(2, &[0, 1])))).unwrap();
        r.patch.detour_back(strip, Some((0, Tap::from_device(&[0, 1], 2)))).unwrap();
    }
    controls.inputs.iter().for_each(|s| s.detour.set_returns(true));
    controls.buses.iter().for_each(|b| b.detour.set_returns(true));
    let mut out = vec![[0.0; 2]; BLOCK];
    let mut pulled = vec![[0.0; 2]; 441];
    let matrix = Matrix::usual(2, &[1]);
    // makes the tables for noise removal, once for each thread
    r.engine.render(Some(0), &mut out, 1, 1);
    let before = USES.get();
    for n in 1..200u64 {
        let now = n * 10_000_000;
        for (tx, level) in &mut r.inputs {
            // stop for a while in the middle, so running dry is covered too
            if !(80..120).contains(&n) {
                tx.push(std::iter::repeat_n([*level; 2], BLOCK), now);
            }
        }
        if n == 100 {
            r.controls.inputs[4].detour.measure();
            r.controls.inputs[8].detour.on.store(false, Relaxed);
            r.controls.buses[3].level.mute.store(true, Relaxed);
            r.controls.close_bus(5);
            r.controls.buses[6].lag.all.set(300.0);
            r.controls.inputs[9].loudness.set_on(false);
            r.controls.inputs[7].width.set(2);
            r.controls.buses[9].width.set(8);
            r.controls.inputs[3].routes.set_grid(4, Some(Grid::default()));
            r.controls.buses[1].outputs.set(Some(matrix));
            effects(false);
        }
        if n == 150 {
            r.controls.buses[1].outputs.set(None);
        }
        r.engine.render(Some(0), &mut out, 1, now);
        receivers.iter_mut().for_each(|rx| rx.pull(&mut pulled, now + 1_000_000));
    }
    assert_eq!(USES.get(), before);
}

#[test]
fn a_master_of_another_rate_gets_the_same_tone() {
    for rate in [44_100u32, 96_000, 48_000] {
        let controls = Arc::new(Controls::default());
        let (mut engine, mut patch) = engine(RATE, controls.clone());
        let (mut tx, rx) = link(RATE, RATE);
        source(&mut patch, 0, Some((0, rx))).unwrap();
        patch.bus(0, Some((0, Tap::to_device(2, &[0, 1])))).unwrap();
        controls.open_bus(0);
        controls.inputs[0].route(0, true);
        let mut master = Master::new(RATE, rate, 1);
        let (mut out, mut sent, mut n) = (vec![], 0usize, 0u64);
        let mut block = [[0.0; 2]; 512];
        while out.len() < rate as usize * 4 {
            n += 1;
            let now = (n as f64 * 512.0 / rate as f64 * 1e9) as u64;
            while (sent + BLOCK) as f64 / RATE as f64 * 1e9 <= now as f64 {
                let tone = |i: usize| ((sent + i) as f64 * 1000.0 / RATE as f64 * std::f64::consts::TAU).sin() as f32;
                tx.push((0..BLOCK).map(|i| [tone(i) * 0.5; 2]), ((sent + BLOCK) as f64 / RATE as f64 * 1e9) as u64);
                sent += BLOCK;
            }
            master.render(&mut engine, 0, &mut block, now);
            out.extend(block.map(|f| f[0]));
        }
        // a sine follows x[n+1] = k x[n] - x[n-1]
        let k = 2.0 * (1000.0 / rate as f32 * std::f32::consts::TAU).cos();
        let worst = out[rate as usize * 2..].windows(3).map(|w| (w[2] - k * w[1] + w[0]).abs()).fold(0.0, f32::max);
        assert!(worst < 1e-3, "{rate} Hz: {worst}");
        assert!(out[rate as usize * 2..].iter().any(|x| *x > 0.45));
    }
}

#[test]
fn a_receiver_that_paused_hears_nothing_old() {
    let (mut tx, mut rx) = link(RATE, RATE);
    let mut out = [[0.0; 2]; BLOCK];
    for n in 1..400u64 {
        let now = n * 10_000_000;
        // the level tells how old the audio is
        tx.push(std::iter::repeat_n([n as f32 / 1000.0; 2], BLOCK), now);
        if n > 300 {
            rx.pull(&mut out, now + 2_000_000);
            // old audio is at most 0.05 loud: the ring filled up after 50 blocks
            let loudest = out.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
            assert!(loudest < 0.001 || loudest > 0.29, "block {n}: {loudest}");
        }
    }
    assert_eq!((rx.stats().underruns(), rx.stats().resyncs()), (0, 0));
    assert!(out[0][0] > 0.39);
}

/// Turns the sound upside down, or stops giving anything.
struct Upside(bool);
impl Insert for Upside {
    fn run(&mut self, audio: &mut [Frame]) -> bool {
        audio.iter_mut().for_each(|f| *f = f.map(|s| -s));
        std::mem::take(&mut self.0)
    }
    fn reset(&mut self) {}
}

#[test]
fn inserts_come_before_the_fader_and_change_without_a_click() {
    let mut r = Rig::new(&[0.2]);
    r.controls.inputs[0].route(0, true);
    near(r.settled(0), 0.2);
    r.patch.input_insert(0, Some(Box::new(Upside(false)))).unwrap();
    let changing = r.run(10, Some(0));
    let step = changing.windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0, f32::max);
    assert!(step < 0.01, "a click of {step}");
    near(r.settled(0), -0.2);
    r.patch.bus_insert(0, Some(Box::new(Upside(false)))).unwrap();
    r.controls.buses[0].level.set_db(-20.0);
    near(r.settled(0), 0.02);
    // its fader has nothing to do with what the insert gets
    r.patch.input_insert(0, None).unwrap();
    near(r.settled(0), -0.02);
    assert!(r.patch.collect().is_some());
}

#[test]
fn a_buss_limiter_comes_after_its_fader() {
    let mut r = Rig::new(&[0.5]);
    r.controls.inputs[0].route(0, true);
    r.controls.inputs[0].route(1, true);
    let bus = &r.controls.clone().buses[0];
    bus.level.set_db(12.0);
    bus.effects.limiter.ceiling.set(-6.0);
    bus.effects.limiter.on.store(true, Relaxed);
    let limit = 10f32.powf(-6.0 / 20.0);
    assert!((r.settled(0)[0] - limit).abs() < 1e-3, "{:?}", r.settled(0));
    assert!((bus.effects.limiter.take_reduction() - 11.98).abs() < 0.1);
    assert!((bus.level.take_peaks()[0] - limit).abs() < 1e-3, "the meter shows what leaves");
    // the compressor comes before the fader, so it isn't changed by it: 10 dB over, at 20 : 1, is 9.5 less
    bus.effects.limiter.on.store(false, Relaxed);
    let compressor = &bus.effects.compressor;
    compressor.threshold.set(-16.02);
    compressor.ratio.set(20.0);
    compressor.on.store(true, Relaxed);
    r.run(100, Some(0));
    let wanted = 0.5 * 10f32.powf((12.0 - 9.5) / 20.0);
    assert!((r.settled(0)[0] - wanted).abs() < 5e-3, "{:?}", r.settled(0));
    // the other bus has its own
    assert!((r.settled(1)[0] - 0.5).abs() < 1e-3);
    // a new bus in its place starts without them
    r.controls.close_bus(0);
    r.run(2, None);
    r.controls.open_bus(0);
    assert!(!bus.effects.compressor.on.load(Relaxed));
}

#[test]
fn what_a_device_turns_down_itself_is_missing_only_there() {
    let mut rig = Rig::new(&[0.8]);
    rig.controls.inputs[0].route(0, true);
    rig.controls.send_bus(0, 1, true);
    // a second way out of the same bus, as Sendspin servers and music programs have
    rig.patch.bus(BUSES, Some((2, Tap::to_device(2, &[0, 1])))).unwrap();
    let level = &rig.controls.buses[0].level;
    level.set_db(-20.0);
    level.set_device(Some(-20.0));
    let all = [rig.settled(0), rig.settled(1), rig.settled(2)];
    near(all[0], 0.8);
    near(all[1], 0.08);
    near(all[2], 0.08);
    rig.controls.buses[0].level.take_peaks();
    rig.run(1, Some(0));
    assert!((rig.controls.buses[0].level.take_peaks()[0] - 0.08).abs() < 1e-3, "meters show what's heard");
    // it turned down less than it should, so the engine does the rest
    rig.controls.buses[0].level.set_device(Some(-14.0));
    near(rig.settled(0), 0.8 * 10f32.powf(-6.0 / 20.0));
    near(rig.settled(1), 0.08);
    // and more: nothing is boosted to make up for it
    rig.controls.buses[0].level.set_device(Some(-40.0));
    near(rig.settled(0), 0.8);
}

#[test]
fn an_input_goes_down_where_it_should_while_another_is_heard() {
    let mut r = Rig::new(&[0.2, 0.4]);
    let c = r.controls.clone();
    let (voice, music) = (&c.inputs[0], &c.inputs[1]);
    [0, 1].iter().for_each(|b| music.route(*b, true));
    voice.route(2, true);
    let ducking = &music.effects.ducking;
    ducking.range.set(20.0);
    ducking.hold.set(0.0);
    ducking.release.set(20.0);
    ducking.listens.store(1, Relaxed);
    ducking.on.store(true, Relaxed);
    near(r.settled(0), 0.04);
    near(r.settled(1), 0.04);
    near(r.settled(2), 0.2);
    music.level.take_peaks();
    r.settled(0);
    assert!((music.level.take_peaks()[0] - 0.04).abs() < 1e-3);
    // only in one bus: then it's as loud itself
    ducking.everywhere.store(false, Relaxed);
    ducking.only.store(1 << 1, Relaxed);
    near(r.settled(0), 0.4);
    near(r.settled(1), 0.04);
    r.settled(1);
    assert!((music.level.take_peaks()[0] - 0.4).abs() < 1e-3);
    // who can't be heard turns nothing down, but the fader's place doesn't matter
    voice.level.set_db(-30.0);
    near(r.settled(1), 0.04);
    voice.level.mute.store(true, Relaxed);
    near(r.settled(1), 0.4);
    voice.level.mute.store(false, Relaxed);
    music.solo.store(true, Relaxed);
    near(r.settled(1), 0.4);
    music.solo.store(false, Relaxed);
    near(r.settled(1), 0.04);
    // the only bus it went down in is gone: that isn't all of them
    c.close_bus(1);
    near(r.settled(0), 0.4);
    ducking.everywhere.store(true, Relaxed);
    near(r.settled(0), 0.04);
    c.close_input(0);
    assert_eq!(ducking.listens.load(Relaxed), 0);
    near(r.settled(0), 0.4);
}

#[test]
fn a_bus_goes_down_before_its_limiter() {
    let mut r = Rig::new(&[0.2, 0.8]);
    let c = r.controls.clone();
    c.inputs[1].route(0, true);
    let effects = &c.buses[0].effects;
    effects.ducking.listens.store(1, Relaxed);
    effects.ducking.range.set(20.0);
    effects.ducking.on.store(true, Relaxed);
    effects.limiter.ceiling.set(-6.0);
    effects.limiter.on.store(true, Relaxed);
    r.settled(0);
    r.settled(0);
    near(r.settled(0), 0.08);
    effects.limiter.take_reduction();
    r.settled(0);
    assert!(effects.limiter.take_reduction() < 1e-3);
}

#[test]
fn ducking_doesnt_click() {
    let mut r = Rig::new(&[0.2, 0.5]);
    let c = r.controls.clone();
    let (voice, ducking) = (&c.inputs[0], &c.inputs[1].effects.ducking);
    c.inputs[1].route(0, true);
    ducking.listens.store(1, Relaxed);
    ducking.on.store(true, Relaxed);
    [(&ducking.range, 40.0), (&ducking.attack, 5.0), (&ducking.hold, 0.0), (&ducking.release, 5.0)]
        .iter()
        .for_each(|(param, value)| param.set(*value));
    let mut all = r.run(30, Some(0));
    for n in 0..12 {
        voice.level.mute.fetch_xor(true, Relaxed);
        ducking.everywhere.store(n % 3 > 0, Relaxed);
        all.extend(r.run(5, Some(0)));
    }
    let steepest = all[RATE as usize / 10..].windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0, f32::max);
    assert!(steepest < 0.005, "{steepest}");
}

#[test]
fn a_strips_sound_can_be_watched() {
    let mut r = Rig::new(&[0.4, 0.2]);
    let c = r.controls.clone();
    c.inputs[0].route(1, true);
    c.inputs[1].route(1, true);
    c.inputs[0].level.set_db(-20.0);
    c.buses[1].level.set_db(-6.0);
    r.settled(1);
    let mut out = [[0.0; 2]; 100];
    let written = c.scope.latest(&mut out);
    r.settled(1);
    assert_eq!((written, c.scope.latest(&mut out), out), (0, 0, [[0.0; 2]; 100]), "nobody watches");
    for (strip, spot, level) in [
        (0, Spot::Equalizer, 0.4),
        (0, Spot::Level, 0.04),
        (1, Spot::Level, 0.2),
        (INPUTS + 1, Spot::Equalizer, 0.24),
        (INPUTS + 1, Spot::Level, 0.24 * 10f32.powf(-6.0 / 20.0)),
    ] {
        c.scope.watch(Some((strip, spot)));
        let before = c.scope.latest(&mut out);
        assert_eq!(out, [[0.0; 2]; 100], "what was heard elsewhere is forgotten");
        r.run(3, Some(1));
        assert_eq!(c.scope.latest(&mut out) - before, 3 * BLOCK as u64);
        out.iter().for_each(|f| near(*f, level));
    }
    // an input that nothing comes to stands still
    c.scope.watch(Some((5, Spot::Level)));
    let before = c.scope.latest(&mut out);
    r.run(3, Some(1));
    assert_eq!(c.scope.latest(&mut out), before);
}

#[test]
fn a_bus_plays_later_but_others_get_it_at_once() {
    let mut r = Rig::new(&[0.5]);
    r.controls.inputs[0].route(0, true);
    r.controls.send_bus(0, 1, true);
    near(r.settled(0), 0.5);
    // when each side ends once the input is muted, in milliseconds: the fader takes a moment itself
    let ends = |r: &mut Rig| {
        r.controls.inputs[0].level.mute.store(true, Relaxed);
        let out = r.run(30, Some(0));
        r.controls.inputs[0].level.mute.store(false, Relaxed);
        [0, 1].map(|side| out.iter().rposition(|f| f[side].abs() > 1e-3).unwrap() as f32 / 48.0)
    };
    let usual = ends(&mut r);
    near(r.settled(0), 0.5);
    let bus = &r.controls.clone().buses[0];
    bus.lag.on.store(true, Relaxed);
    bus.lag.all.set(100.0);
    near(r.settled(0), 0.5);
    r.patch.line(0, Some(Box::new(Line::new(RATE)))).unwrap();
    bus.lag.channels[1].set(50.0);
    r.run(40, Some(0));
    near(r.settled(0), 0.5);
    let later = ends(&mut r);
    assert_eq!([later[0] - usual[0], later[1] - usual[1]], [100.0, 150.0]);
    // the other one gets the sound without that
    near(r.run(8, Some(1))[7 * BLOCK], 0.5);
    // and so does what follows in the place of a closed one
    r.controls.close_bus(0);
    assert!(!bus.lag.on.load(Relaxed) && bus.lag.all.get() == 0.0);
}

#[test]
fn loudness_is_measured_after_the_fader() {
    let mut r = Rig::new(&[0.1]);
    let (input, bus) = (&r.controls.clone().inputs[0], &r.controls.clone().buses[0]);
    input.route(0, true);
    let tone = |r: &mut Rig, blocks: usize| {
        let mut out = vec![[0.0; 2]; BLOCK];
        for _ in 0..blocks {
            r.blocks += 1;
            let now = r.blocks * 10_000_000;
            // whole periods of 1 kHz in each block
            let wave = (0..BLOCK).map(|i| [0.1 * (i as f32 / 48.0 * std::f32::consts::TAU).sin(); 2]);
            r.inputs[0].0.push(wave, now);
            r.engine.render(Some(0), &mut out, 1, now);
        }
    };
    let (mut of_input, mut of_bus) = (Loudness::new(&input.loudness), Loudness::new(&bus.loudness));
    input.loudness.set_on(true);
    bus.loudness.set_on(true);
    input.level.set_db(-6.0);
    bus.level.set_db(3.0);
    tone(&mut r, 100);
    of_input.start();
    of_bus.start();
    [(&mut of_input, &input.loudness), (&mut of_bus, &bus.loudness)].into_iter().for_each(|(l, s)| {
        l.read(s);
        l.start();
    });
    tone(&mut r, 400);
    of_input.read(&input.loudness);
    of_bus.read(&bus.loudness);
    let (a, b) = (of_input.measured(), of_bus.measured());
    // a tone of -20 dB on both sides is -20 LUFS
    assert!((a.integrated.unwrap() + 26.0).abs() < 0.1 && (b.integrated.unwrap() + 23.0).abs() < 0.1, "{a:?} {b:?}");
    assert!((b.peak.unwrap() + 23.0).abs() < 0.2 && (b.seconds - 4.0).abs() < 0.11, "{b:?}");
    // nothing more comes once it's off, and a silent input still has time
    bus.loudness.set_on(false);
    r.controls.inputs[1].loudness.set_on(true);
    let mut silent = Loudness::new(&r.controls.inputs[1].loudness);
    silent.start();
    tone(&mut r, 100);
    of_bus.read(&bus.loudness);
    silent.read(&r.controls.inputs[1].loudness);
    assert_eq!(of_bus.measured(), b);
    assert!((silent.measured().seconds - 1.0).abs() < 0.11 && silent.measured().integrated.is_none());
}

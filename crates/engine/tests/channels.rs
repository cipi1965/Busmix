//! Strips with more than two channels, and devices that several strips share.

use busmix_engine::*;
use std::sync::Arc;

const RATE: u32 = 48_000;
const BLOCK: usize = 480;

/// One device with many channels, which all have a level of their own, and one it plays to.
struct Rig {
    engine: Engine,
    patch: Patch,
    controls: Arc<Controls>,
    device: Sender,
    levels: Vec<f32>,
    pairs: usize,
    blocks: u64,
}

impl Rig {
    /// The channels of the input device have the levels 0.01, 0.02 and so on. The output has so many pairs.
    fn new(channels: usize, pairs: usize) -> Self {
        let controls = Arc::new(Controls::default());
        let (engine, mut patch) = engine(RATE, controls.clone());
        let (device, rx) = direct(RATE, channels.div_ceil(2));
        patch.feed(0, Some(rx)).unwrap();
        let levels = (0..channels.next_multiple_of(2)).map(|c| if c < channels { level(c) } else { 0.0 }).collect();
        Self { engine, patch, controls, device, levels, pairs, blocks: 0 }
    }
    fn input(&mut self, input: usize, width: usize, channels: &[usize]) {
        self.controls.inputs[input].width.set(width);
        self.patch.source(input, Some((input, 0, Tap::from_device(channels, width)))).unwrap();
    }
    fn bus(&mut self, bus: usize, width: usize, channels: &[usize]) {
        if !self.controls.is_open(bus) {
            self.controls.open_bus(bus);
        }
        self.controls.buses[bus].width.set(width);
        self.patch.bus(bus, Some((0, Tap::to_device(width, channels)))).unwrap();
    }
    fn block(&mut self) -> Vec<Frame> {
        self.blocks += 1;
        let now = self.blocks * 10_000_000;
        let frame: Vec<Frame> = self.levels.chunks(2).map(|p| [p[0], p[1]]).collect();
        self.device.push((0..BLOCK * frame.len()).map(|i| frame[i % frame.len()]), now);
        let mut out = vec![[9.0; 2]; BLOCK * self.pairs];
        self.engine.render(Some(0), &mut out, self.pairs, now);
        out
    }
    /// What each channel of the output has in the end
    fn settled(&mut self) -> Vec<f32> {
        let out = (0..30).map(|_| self.block()).last().unwrap();
        out[out.len() - self.pairs..].as_flattened().to_vec()
    }
    fn expect(&mut self, wanted: &[f32]) {
        let got = self.settled();
        assert!(got.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 1e-4), "{got:?} instead of {wanted:?}");
        assert!(got[wanted.len()..].iter().all(|x| *x == 0.0), "{got:?} has more than {wanted:?}");
    }
}

/// Of a channel, counted from 0
fn level(channel: usize) -> f32 {
    (channel + 1) as f32 / 100.0
}

#[test]
fn every_channel_goes_through_every_width() {
    for width in [2, 4, 6, 8] {
        let all: Vec<_> = (0..width).collect();
        let mut r = Rig::new(8, 4);
        r.input(0, width, &all);
        r.bus(0, width, &all);
        r.controls.inputs[0].route(0, true);
        let wanted: Vec<_> = all.iter().map(|c| level(*c)).collect();
        r.expect(&wanted);
        let peaks = [r.controls.inputs[0].level.take_peaks(), r.controls.buses[0].level.take_peaks()];
        for peaks in peaks {
            assert!((0..CHANNELS).all(|c| (peaks[c] - wanted.get(c).unwrap_or(&0.0)).abs() < 1e-4), "{peaks:?}");
        }
        // through another bus
        r.bus(1, width, &[]);
        r.controls.inputs[0].route(0, false);
        r.controls.inputs[0].route(1, true);
        assert!(r.controls.send_bus(1, 0, true));
        r.expect(&wanted);
        // the faders move all of them
        r.controls.inputs[0].level.set_db(-6.0206);
        r.controls.buses[0].level.set_db(-6.0206);
        r.expect(&wanted.iter().map(|w| w / 4.0).collect::<Vec<_>>());
    }
}

#[test]
fn every_crossing_of_the_grid() {
    let all = [0, 1, 2, 3, 4, 5, 6, 7];
    let mut r = Rig::new(8, 4);
    r.input(0, 8, &all);
    r.bus(0, 8, &all);
    r.bus(1, 8, &[]);
    let c = r.controls.clone();
    c.inputs[0].route(0, true);
    for from in 0..CHANNELS {
        for to in 0..CHANNELS {
            let mut grid = Grid::default();
            grid.set(from, to, Cell { on: true, db: -6.0 });
            c.inputs[0].routes.set_grid(0, Some(grid));
            let mut wanted = [0.0; CHANNELS];
            wanted[to] = level(from) * 10f32.powf(-0.3);
            r.expect(&wanted);
        }
    }
    // from bus to bus as well: turned around
    c.inputs[0].routes.set_grid(0, None);
    c.inputs[0].route(0, false);
    c.inputs[0].route(1, true);
    let mut grid = Grid::default();
    (0..CHANNELS).for_each(|i| grid.set(i, 7 - i, Cell { on: true, db: 0.0 }));
    c.buses[1].routes.set_grid(0, Some(grid));
    assert!(c.send_bus(1, 0, true));
    r.expect(&all.map(|i| level(7 - i)));
    // the route's own level works on all of it
    c.buses[1].routes.set_db(0, -6.0206);
    r.expect(&all.map(|i| level(7 - i) / 2.0));
    assert_eq!(c.buses[1].routes.grid(0), Some(grid));
    c.close_bus(0);
    c.open_bus(0);
    assert_eq!(c.buses[1].routes.grid(0), None, "something new in its place starts as usual");
}

#[test]
fn other_widths_fold_and_lose_nothing() {
    let three = 10f32.powf(-3.0 / 20.0);
    let six = 10f32.powf(-6.0 / 20.0);
    let mut r = Rig::new(8, 4);
    r.input(0, 6, &[0, 1, 2, 3, 4, 5]);
    r.bus(0, 2, &[0, 1]);
    r.controls.inputs[0].route(0, true);
    let both = 0.03 * three + 0.04 * six;
    r.expect(&[0.01 + both + 0.05 * three, 0.02 + both + 0.06 * three]);
    r.input(0, 4, &[0, 1, 2, 3]);
    r.expect(&[0.04, 0.06]);
    // two channels into eight
    r.input(0, 2, &[0, 1]);
    r.bus(0, 8, &[0, 1, 2, 3, 4, 5, 6, 7]);
    r.expect(&[0.01, 0.02]);
}

#[test]
fn strips_share_a_device() {
    // two inputs and two buses on one interface: 1 and 2, and 3 and 4
    let mut r = Rig::new(4, 2);
    r.input(0, 2, &[0, 1]);
    r.input(1, 2, &[2, 3]);
    r.bus(0, 2, &[0, 1]);
    r.bus(1, 2, &[2, 3]);
    let c = r.controls.clone();
    c.inputs[0].route(1, true);
    c.inputs[1].route(0, true);
    r.expect(&[0.03, 0.04, 0.01, 0.02]);
    // both on the same channels are mixed
    r.bus(1, 2, &[0, 1]);
    r.expect(&[0.04, 0.06]);
    // one channel for both sides, and both sides in one
    r.input(0, 2, &[3]);
    r.input(1, 2, &[1, 2]);
    r.bus(0, 2, &[3]);
    r.bus(1, 2, &[2, 0]);
    r.expect(&[0.04, 0.0, 0.04, 0.025]);
}

#[test]
fn channels_a_device_lacks_are_silent() {
    let mut r = Rig::new(3, 1);
    r.input(0, 4, &[2, 3, 4, 5]);
    r.bus(0, 4, &[0, 1, 2, 3]);
    r.controls.inputs[0].route(0, true);
    r.expect(&[0.03, 0.0]);
}

#[test]
fn a_wide_link_keeps_its_channels_together() {
    // other clocks and rates, through eight pairs and a master of another rate
    let (mut tx, rx) = link_wide(44_100, RATE, 8);
    let controls = Arc::new(Controls::default());
    let (mut engine, mut patch) = engine(RATE, controls.clone());
    patch.feed(3, Some(rx)).unwrap();
    let channels = [15, 14, 9, 8, 4, 5, 1, 0];
    controls.inputs[0].width.set(8);
    patch.source(0, Some((0, 3, Tap::from_device(&channels, 8)))).unwrap();
    controls.open_bus(0);
    controls.buses[0].width.set(8);
    controls.inputs[0].route(0, true);
    patch.bus(0, Some((2, Tap::to_device(8, &[0, 1, 2, 3, 4, 5, 6, 7])))).unwrap();
    let (to, mut second) = link_wide(RATE, 96_000, 4);
    patch.output(2, Some(to)).unwrap();
    let mut master = Master::new(RATE, 96_000, 4);
    let mut out = vec![[0.0; 2]; 960 * 4];
    let mut sent = 0;
    for n in 1..300u64 {
        let now = n * 10_000_000;
        // a tone, louder in each channel
        let frame = |i: usize| ((i as f64 * 441.0 / 44_100.0 * std::f64::consts::TAU).sin()) as f32;
        let pairs = (0..441 * 8).map(|i| [level(i % 8 * 2), level(i % 8 * 2 + 1)].map(|l| l * frame(sent + i / 8)));
        tx.push(pairs, now);
        sent += 441;
        for followed in [false, true] {
            match followed {
                false => master.render(&mut engine, 2, &mut out, now),
                true => second.pull(&mut out, now + 1_000_000),
            }
            if n < 100 {
                continue;
            }
            for frame in out.chunks(4) {
                let first = frame[0][0] / level(15);
                for (c, sample) in frame.as_flattened().iter().enumerate() {
                    assert!((sample - first * level(channels[c])).abs() < 1e-5, "channel {c}: {frame:?}");
                }
            }
            let peak = out.iter().step_by(4).fold(0f32, |p, f| p.max(f[0].abs()));
            assert!((peak - 0.16).abs() < 1e-3, "{peak}");
        }
    }
    assert_eq!((second.stats().underruns(), second.stats().resyncs()), (0, 0));
}

#[test]
fn changes_dont_click_and_effects_keep_the_balance() {
    let all = [0, 1, 2, 3, 4, 5, 6, 7];
    let mut r = Rig::new(8, 4);
    r.levels.iter_mut().for_each(|l| *l *= 5.0);
    r.input(0, 8, &all);
    r.bus(0, 8, &all);
    let c = r.controls.clone();
    c.inputs[0].route(0, true);
    r.settled();
    let mut before = r.settled();
    for change in 0..4 {
        let mut grid = c.inputs[0].routes.grid(0).unwrap_or(Grid::usual(8, 8));
        match change {
            0 => grid.set(7, 0, Cell { on: true, db: 0.0 }),
            1 => grid.set(6, 6, Cell { on: false, db: 0.0 }),
            2 => grid.set(7, 0, Cell { on: true, db: -20.0 }),
            _ => grid = Grid::usual(8, 8),
        }
        c.inputs[0].routes.set_grid(0, Some(grid));
        for _ in 0..30 {
            for frame in r.block().chunks(4) {
                let frame = frame.as_flattened();
                let step = frame.iter().zip(&before).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(step < 0.003, "a step of {step}");
                before.copy_from_slice(frame);
            }
        }
    }
    // only channel 8 is above the threshold, but all go down with it
    let compressor = &c.inputs[0].effects.compressor;
    compressor.threshold.set(-10.0);
    compressor.ratio.set(4.0);
    compressor.on.store(true, std::sync::atomic::Ordering::Relaxed);
    (0..5).for_each(|_| drop(r.settled()));
    let got = r.settled();
    let down = got[7] / 0.4;
    assert!((0.8..0.9).contains(&down), "{down}");
    assert!(all.iter().all(|i| (got[*i] - 5.0 * level(*i) * down).abs() < 1e-3), "{got:?}");
}

#[test]
fn a_bus_goes_through_a_matrix_to_its_device() {
    let on = |db: f32| Cell { on: true, db };
    let mut r = Rig::new(8, 32);
    r.input(0, 8, &[0, 1, 2, 3, 4, 5, 6, 7]);
    r.bus(0, 8, &[0, 1, 2, 3, 4, 5, 6, 7]);
    r.controls.inputs[0].route(0, true);
    // each crossing alone, and nothing anywhere else
    for (from, to) in (0..8).flat_map(|i| (0..64).map(move |j| (i, j))) {
        let mut matrix = Matrix::default();
        matrix.set(from, to, on(0.0));
        r.controls.buses[0].outputs.set(Some(matrix));
        // long enough for the gains to arrive
        let out = (0..12).map(|_| r.block()).last().unwrap();
        for (at, x) in out[out.len() - 32..].as_flattened().iter().enumerate() {
            let wanted = if at == to { level(from) } else { 0.0 };
            assert!((x - wanted).abs() < 1e-6, "{from} to {to}: {x} in {at}");
        }
    }
    // several, with levels, and another bus in the same place
    let mut matrix = Matrix::default();
    for (i, j, db) in [(0, 0, 0.0), (1, 0, -6.0), (2, 63, 0.0), (0, 63, -20.0)] {
        matrix.set(i, j, on(db));
    }
    r.controls.buses[0].outputs.set(Some(matrix));
    assert_eq!(matrix.channels(), [0, 63]);
    r.bus(1, 2, &[0, 1]);
    r.controls.inputs[0].route(1, true);
    r.controls.inputs[0].routes.set_grid(1, Some(Grid::usual(2, 2)));
    let got = r.settled();
    let db = |db: f32| 10f32.powf(db / 20.0);
    let wanted = [2.0 * level(0) + level(1) * db(-6.0), level(1), level(2) + level(0) * db(-20.0)];
    assert!((got[0] - wanted[0]).abs() < 1e-5 && (got[1] - wanted[1]).abs() < 1e-5, "{got:?}");
    assert!((got[63] - wanted[2]).abs() < 1e-5 && got[2..63].iter().all(|x| *x == 0.0), "{got:?}");
}

#[test]
fn a_matrix_comes_and_goes_without_a_click() {
    for (width, usual) in [(2, vec![0, 1]), (2, vec![2]), (6, vec![0, 1]), (8, vec![0, 1, 2, 3, 4, 5, 6, 7])] {
        let mut r = Rig::new(8, 4);
        r.input(0, width, &(0..width).collect::<Vec<_>>());
        r.bus(0, width, &usual);
        r.controls.inputs[0].route(0, true);
        let before = r.settled();
        let mut last = before.clone();
        let mut smooth = |r: &mut Rig, blocks: usize| {
            for _ in 0..blocks {
                for frame in r.block().chunks(4) {
                    let now = frame.as_flattened();
                    let jump = now.iter().zip(&last).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                    assert!(jump < 0.002, "{width} {usual:?}: {jump}");
                    last = now.to_vec();
                }
            }
        };
        // the same as the usual one is no change, but for its steps of half a dB
        let same = Matrix::usual(width, &usual);
        r.controls.buses[0].outputs.set(Some(same));
        smooth(&mut r, 20);
        r.expect(&before.iter().map(|x| x * 1.0).collect::<Vec<_>>());
        let mut swapped = Matrix::default();
        swapped.set(0, 7, Cell { on: true, db: 0.0 });
        r.controls.buses[0].outputs.set(Some(swapped));
        smooth(&mut r, 30);
        r.controls.buses[0].outputs.set(None);
        smooth(&mut r, 30);
        assert_eq!(r.settled(), before, "exactly as it was");
    }
}

#[test]
fn a_new_tap_takes_over_from_a_matrix() {
    let mut r = Rig::new(2, 4);
    r.input(0, 2, &[0, 1]);
    r.bus(0, 2, &[0, 1]);
    r.controls.inputs[0].route(0, true);
    let mut custom = Matrix::default();
    custom.set(0, 4, Cell { on: true, db: 0.0 });
    r.controls.buses[0].outputs.set(Some(custom));
    let mut last = r.settled();
    // as the session does it: the matrix first, then the same as a tap, then no matrix
    for step in 0..3 {
        match step {
            0 => r.controls.buses[0].outputs.set(Some(Matrix::usual(2, &[2, 3]))),
            1 => r.bus(0, 2, &[2, 3]),
            _ => r.controls.buses[0].outputs.set(None),
        }
        // the first two while the gains still move
        for _ in 0..if step == 2 { 30 } else { 1 } {
            for frame in r.block().chunks(4) {
                let now = frame.as_flattened();
                assert!(now[..2] == [0.0, 0.0], "nothing in the outputs from before the matrix");
                assert!(now.iter().zip(&last).all(|(a, b)| (a - b).abs() < 0.002), "{step}");
                last = now.to_vec();
            }
        }
    }
    assert_eq!(last, [0.0, 0.0, level(0), level(1), 0.0, 0.0, 0.0, 0.0]);
}

/// A single channel is the same on both sides, wherever it goes and whatever it comes from.
#[test]
fn one_channel_is_on_both_sides() {
    let (left, right) = (level(0), level(1));
    let middle = (left + right) / 2.0;
    let mut r = Rig::new(8, 4);
    r.input(0, 1, &[0, 1]);
    r.bus(0, 2, &[0, 1]);
    r.controls.inputs[0].route(0, true);
    r.expect(&[middle, middle]);
    assert!(r.controls.inputs[0].level.take_peaks()[..2].iter().all(|p| (p - middle).abs() < 1e-4));
    // from one channel, it's as loud as that
    r.input(0, 1, &[1]);
    r.expect(&[right, right]);
    // only to one side
    let mut grid = Grid::usual(1, 2);
    grid.set(0, 0, Cell { on: false, db: 0.0 });
    r.controls.inputs[0].routes.set_grid(0, Some(grid));
    r.expect(&[0.0, right]);
    r.controls.inputs[0].routes.set_grid(0, None);
    // into a wide one it's in front
    r.bus(0, 6, &[0, 1, 2, 3, 4, 5]);
    r.expect(&[right, right]);

    // a bus with one channel, from both sides
    r.input(0, 2, &[0, 1]);
    r.bus(0, 1, &[0, 1]);
    r.expect(&[middle, middle]);
    // not those from before
    r.controls.buses[0].level.take_peaks();
    r.block();
    assert!(r.controls.buses[0].level.take_peaks()[..2].iter().all(|p| (p - middle).abs() < 1e-4));
    r.bus(0, 1, &[5]);
    r.expect(&[0.0, 0.0, 0.0, 0.0, 0.0, middle]);
    r.bus(0, 1, &[0, 1]);
    // from one to one
    r.input(0, 1, &[0]);
    r.expect(&[left, left]);
    // and on to another one
    r.bus(1, 2, &[2, 3]);
    assert!(r.controls.send_bus(0, 1, true));
    r.expect(&[left, left, left, left]);
    // from films
    r.input(0, 6, &[0, 1, 2, 3, 4, 5]);
    let gains = [-6.0f32, -6.0, -3.0, -6.0, -9.0, -9.0].map(|db| 10f32.powf(db / 20.0));
    let film: f32 = gains.iter().enumerate().map(|(c, g)| g * level(c)).sum();
    r.expect(&[film, film, film, film]);
}

/// Back and forth, what was there before isn't heard any more.
#[test]
fn one_channel_becomes_two_again() {
    let mut r = Rig::new(2, 1);
    r.bus(0, 2, &[0, 1]);
    r.controls.inputs[0].route(0, true);
    for _ in 0..3 {
        r.input(0, 1, &[0, 1]);
        r.controls.buses[0].width.set(1);
        r.expect(&[0.015, 0.015]);
        r.input(0, 2, &[0, 1]);
        r.controls.buses[0].width.set(2);
        r.expect(&[level(0), level(1)]);
    }
}

//! More channels out of few, and fewer out of many.

use busmix_engine::*;
use std::f32::consts::{FRAC_1_SQRT_2, TAU};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

const RATE: u32 = 48_000;
const BLOCK: usize = 480;
/// What adaptive downmixes and surround take, in samples
const DOWN: usize = 512;
const UP: usize = 1024;

/// What an input has at a time: a sample for each channel
type Sound = fn(usize) -> [f32; CHANNELS];

struct Rig {
    engine: Engine,
    patch: Patch,
    controls: Arc<Controls>,
    device: Sender,
    pairs: usize,
    blocks: u64,
    block: usize,
}

impl Rig {
    /// An input with so many channels, and a bus with so many that goes to a device with as many as `device`
    fn new(from: usize, to: usize, device: usize) -> Self {
        let controls = Arc::new(Controls::default());
        let (engine, mut patch) = engine(RATE, controls.clone());
        let (rig_device, rx) = direct(RATE, CHANNELS / 2);
        patch.feed(0, Some(rx)).unwrap();
        controls.inputs[0].width.set(from);
        patch.source(0, Some((0, 0, Tap::from_device(&(0..from).collect::<Vec<_>>(), from)))).unwrap();
        controls.open_bus(0);
        controls.buses[0].width.set(to);
        patch.bus(0, Some((0, Tap::to_device(to, &(0..device).collect::<Vec<_>>())))).unwrap();
        controls.inputs[0].route(0, true);
        patch.converter(0, Some(0), Some(Box::new(Converter::new(RATE)))).unwrap();
        patch.converter(INPUTS, None, Some(Box::new(Converter::new(RATE)))).unwrap();
        Self { engine, patch, controls, device: rig_device, pairs: device.div_ceil(2), blocks: 0, block: BLOCK }
    }
    fn mixed(from: usize, to: usize, mix: Mix) -> Self {
        let rig = Self::new(from, to, to);
        rig.controls.inputs[0].routes.set_mix(0, mix);
        rig
    }
    fn routes(&self) -> &Routes {
        &self.controls.inputs[0].routes
    }
    /// Each channel of the output for so many blocks
    fn play(&mut self, sound: Sound, blocks: usize) -> Vec<Vec<f32>> {
        let mut all = vec![vec![]; 2 * self.pairs];
        for _ in 0..blocks {
            let start = self.blocks as usize * self.block;
            self.blocks += 1;
            let now = self.blocks * self.block as u64 * 1_000_000_000 / RATE as u64;
            let frames = (start..start + self.block).flat_map(|t| {
                let s = sound(t);
                [[s[0], s[1]], [s[2], s[3]], [s[4], s[5]], [s[6], s[7]]]
            });
            self.device.push(frames.collect::<Vec<_>>().into_iter(), now);
            let mut out = vec![[9.0; 2]; self.block * self.pairs];
            self.engine.render(Some(0), &mut out, self.pairs, now);
            for (i, x) in out.as_flattened().iter().enumerate() {
                all[i % (2 * self.pairs)].push(*x);
            }
        }
        all
    }
    /// The same once everything has settled, and when that begins
    fn settled(&mut self, sound: Sound) -> (Vec<Vec<f32>>, usize) {
        let start = 50;
        (self.play(sound, 200).into_iter().map(|c| c[start * BLOCK..].to_vec()).collect(), start * BLOCK)
    }
}

/// Noise that's the same each time, another one for each `seed`
fn noise(t: usize, seed: u64) -> f32 {
    let mut x = (t as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ seed.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ x >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ x >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((x ^ x >> 31) as u32 as f32 / u32::MAX as f32 - 0.5) * 0.2
}
fn power(all: &[f32]) -> f32 {
    all.iter().map(|x| x * x).sum::<f32>() / all.len() as f32
}
/// In dB
fn level(all: &[f32], beside: &[f32]) -> f32 {
    10.0 * (power(all) / power(beside)).log10()
}
/// From -1 to 1
fn alike(a: &[f32], b: &[f32]) -> f32 {
    let both = a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>() / a.len() as f32;
    both / (power(a) * power(b)).sqrt()
}
fn heard(sound: Sound, channel: usize, start: usize, count: usize) -> Vec<f32> {
    (start..start + count).map(|t| sound(t)[channel]).collect()
}
fn close(a: f32, b: f32, by: f32) {
    assert!((a - b).abs() < by, "{a} instead of {b}");
}
/// The most two differ
fn apart(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}

#[test]
fn one_channel_alone_is_only_late() {
    let left: Sound = |t| [noise(t, 1), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let (out, start) = Rig::mixed(6, 2, Mix::Adaptive).settled(left);
    assert!(apart(&out[0], &heard(left, 0, start - DOWN, out[0].len())) < 1e-4);
    assert!(power(&out[1]) < 1e-12);
    let (out, start) = Rig::mixed(2, 6, Mix::Surround).settled(left);
    assert!(apart(&out[0], &heard(left, 0, start - UP, out[0].len())) < 1e-3);
    assert!(out[1..].iter().all(|c| level(c, &out[0]) < -40.0));
    assert_eq!(Mix::Adaptive.delay(6, RATE), 1000.0 * DOWN as f32 / RATE as f32);
    assert_eq!((Mix::Surround.delay(2, RATE), Mix::Surround.delay(6, RATE)), (1000.0 * UP as f32 / RATE as f32, 0.0));
}

#[test]
fn what_would_cancel_itself_is_heard() {
    // the surround has the front upside down: as loud as the matrix lets them be, they'd be gone
    let flipped: Sound = |t| {
        let (l, r) = (noise(t, 1), noise(t, 2));
        [l, r, 0.0, 0.0, -l, -r, 0.0, 0.0]
    };
    for (mix, wanted, by) in [(Mix::Plain, None, 0.0), (Mix::Adaptive, Some(10.0 * 2f32.log10()), 1.5)] {
        let mut rig = Rig::mixed(6, 2, mix);
        let mut grid = Downmix::Standard.grid(6, 2);
        [(4, 0), (5, 1)].into_iter().for_each(|(i, j)| grid.set(i, j, Cell { on: true, db: 0.0 }));
        rig.routes().set_grid(0, Some(grid));
        let (out, start) = rig.settled(flipped);
        let one = heard(flipped, 0, start, out[0].len());
        match wanted {
            None => assert!(level(&out[0], &one) < -60.0),
            Some(db) => close(level(&out[0], &one), db, by),
        }
        // both sides stay apart
        assert!(mix == Mix::Plain || alike(&out[0], &out[1]).abs() < 0.05);
    }
}

#[test]
fn what_is_different_stays_as_loud() {
    let all: Sound = |t| std::array::from_fn(|c| noise(t, c as u64 + 1));
    let (plain, _) = Rig::mixed(8, 2, Mix::Plain).settled(all);
    let (adaptive, _) = Rig::mixed(8, 2, Mix::Adaptive).settled(all);
    close(level(&adaptive[0], &plain[0]), 0.0, 0.5);
    // and is nearly the same
    let late = |c: usize| alike(&adaptive[c][DOWN..], &plain[c][..plain[c].len() - DOWN]);
    assert!(late(0) > 0.97 && late(1) > 0.97, "{} {}", late(0), late(1));
}

#[test]
fn levels_for_fewer_channels_are_the_standard_ones() {
    let on = |grid: Grid, to: usize| -> Vec<Vec<f32>> {
        let cell = |i, j| Some(grid.cell(i, j)).filter(|c| c.on).map_or(-99.0, |c| c.db);
        (0..to).map(|j| (0..6).map(|i| cell(i, j)).collect()).collect()
    };
    let off = -99.0;
    // ITU-R BS.775-4, table 2
    assert_eq!(on(Downmix::Standard.grid(6, 1), 1), [[-3.0, -3.0, 0.0, off, -6.0, -6.0]]);
    let stereo = [[0.0, off, -3.0, off, -3.0, off], [off, 0.0, -3.0, off, off, -3.0]];
    assert_eq!(on(Downmix::Standard.grid(6, 2), 2), stereo);
    let four = [[0.0, off, -3.0, off, off, off], [off, 0.0, -3.0, off, off, off]];
    let four = [four[0], four[1], [off, off, off, off, 0.0, off], [off, off, off, off, off, 0.0]];
    assert_eq!(on(Downmix::Standard.grid(6, 4), 4), four);
    for (from, to) in [(6, 1), (6, 2), (6, 4), (8, 1), (8, 2), (8, 4), (8, 6)] {
        assert!(Downmix::fits(from, to));
        assert_eq!(Downmix::Film.grid(from, to), Grid::usual(from, to));
        let voices = Downmix::ClearVoices.grid(from, to);
        assert!((0..from).all(|i| (0..to).any(|j| voices.cell(i, j).on)), "{from} to {to}");
    }
    assert!(!Downmix::fits(4, 2) && !Downmix::fits(6, 6) && !Downmix::fits(6, 8));
}

#[test]
fn the_middle_is_in_the_centre() {
    let middle: Sound = |t| [noise(t, 1), noise(t, 1), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    for (percent, side) in [(100, 0.0), (70, 0.3), (0, 1.0)] {
        let mut rig = Rig::mixed(2, 6, Mix::Surround);
        rig.routes().set_centre(0, percent);
        let (out, start) = rig.settled(middle);
        let original = heard(middle, 0, start - UP, out[0].len());
        // what's gone from the sides is in the centre, so a downmix has all of it again
        let again: Vec<_> = out[0].iter().zip(&out[2]).map(|(l, c)| l + c * FRAC_1_SQRT_2).collect();
        assert!(apart(&again, &original) < 1e-3, "{}", apart(&again, &original));
        close((power(&out[0]) / power(&original)).sqrt(), side, 0.01);
        // nothing of it is behind, and the bass is off at first
        assert!(out[3..].iter().all(|c| level(c, &original) < -40.0));
    }
}

#[test]
fn the_room_is_behind() {
    // a voice in the middle, in a room that's different on both sides
    let room: Sound = |t| {
        let voice = noise(t, 1);
        [voice + 0.3 * noise(t, 2), voice + 0.3 * noise(t, 3), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
    };
    for to in [6, 8] {
        let mut rig = Rig::mixed(2, to, Mix::Surround);
        rig.routes().set_centre(0, 100);
        let (out, start) = rig.settled(room);
        let original = |c| heard(room, c, start - UP, out[0].len());
        let all: f32 = out.iter().map(|c| power(c)).sum();
        close(10.0 * (all / (power(&original(0)) + power(&original(1)))).log10(), 0.0, 0.5);
        let behind: f32 = out[4..].iter().map(|c| power(c)).sum();
        let before = 2.0 * 0.09 * power(&heard(|t| [noise(t, 2); 8], 0, start, out[0].len()));
        close(10.0 * (behind / before).log10(), -3.0, 1.5);
        // no two speakers have the same there, nor what's in front
        for a in 4..to {
            for b in (0..a).filter(|b| *b != 3) {
                assert!(alike(&out[a], &out[b]).abs() < 0.3, "{a} and {b}: {}", alike(&out[a], &out[b]));
            }
        }
    }
}

#[test]
fn every_speaker_has_the_same() {
    let sides: Sound = |t| [noise(t, 1), noise(t, 2), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let mut rig = Rig::mixed(2, 8, Mix::Everywhere);
    let (out, start) = rig.settled(sides);
    for (c, out) in out.iter().enumerate().filter(|(c, _)| ![2, 3].contains(c)) {
        let wanted: Vec<_> = heard(sides, c % 2, start, out.len()).iter().map(|x| x * 0.70795).collect();
        assert!(apart(out, &wanted) < 1e-4, "{c}");
    }
    let (left, right) = (heard(sides, 0, start, out[2].len()), heard(sides, 1, start, out[2].len()));
    let both: Vec<_> = left.iter().zip(right).map(|(l, r)| (l + r) * 0.50119).collect();
    assert!(apart(&out[2], &both) < 1e-4);
    assert_eq!(power(&out[3]), 0.0);
}

#[test]
fn only_bass_is_in_the_bass() {
    fn tone(t: usize, hz: f32) -> [f32; CHANNELS] {
        let x = (TAU * hz * (t % RATE as usize) as f32 / RATE as f32).sin() * 0.1;
        [x, x, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
    }
    for mix in [Mix::Everywhere, Mix::Surround] {
        for (sound, low) in [((|t| tone(t, 40.0)) as Sound, true), (|t| tone(t, 1000.0), false)] {
            let mut rig = Rig::mixed(2, 6, mix);
            let mut grid = mix.grid(2, 6);
            assert!(!grid.cell(3, 3).on);
            grid.set(3, 3, Cell { on: true, db: 0.0 });
            rig.routes().set_grid(0, Some(grid));
            let (out, start) = rig.settled(sound);
            let level = level(&out[3], &heard(sound, 0, start, out[3].len()));
            assert!(if low { level.abs() < 0.5 } else { level < -60.0 }, "{mix:?} {level}");
        }
    }
}

#[test]
fn surround_of_its_own_is_kept() {
    let all: Sound = |t| std::array::from_fn(|c| noise(t, c as u64 + 1));
    // the front is late too, as everything is
    let (out, start) = Rig::mixed(4, 6, Mix::Surround).settled(all);
    for (c, own) in [(4, 2), (5, 3)] {
        assert!(apart(&out[c], &heard(all, own, start - UP, out[c].len())) < 1e-4);
    }
    // from 6 to 8 only that is shared, and nothing is late
    let (out, start) = Rig::mixed(6, 8, Mix::Surround).settled(all);
    for (c, out) in out.iter().enumerate().take(4) {
        assert!(apart(out, &heard(all, c, start, out.len())) < 1e-5);
    }
    for (c, own) in [(4, 4), (5, 5), (6, 4), (7, 5)] {
        close(level(&out[c], &heard(all, own, start, out[c].len())), -3.0, 0.3);
    }
    assert!(alike(&out[4], &out[6]).abs() < 0.3);
}

#[test]
fn a_device_gets_fewer_channels_too() {
    let flipped: Sound = |t| {
        let x = noise(t, 1);
        [x, 0.0, 0.0, 0.0, -x, 0.0, 0.0, 0.0]
    };
    let mut rig = Rig::new(6, 6, 2);
    let outputs = |rig: &Rig, adaptive| rig.controls.buses[0].outputs.set_adaptive(adaptive);
    let (plain, start) = rig.settled(flipped);
    let one = heard(flipped, 0, start, plain[0].len());
    // -3 dB of it is missing
    assert!(level(&plain[0], &one) < -10.0);
    outputs(&rig, true);
    let out = rig.settled(flipped).0;
    close(level(&out[0], &one), 10.0 * 1.5f32.log10(), 1.5);
    assert!(power(&out[1]) < 1e-12);
    // with one that's changed by hand, to one side only
    let mut matrix = Matrix::default();
    matrix.set(0, 1, Cell { on: true, db: 0.0 });
    rig.controls.buses[0].outputs.set(Some(matrix));
    let out = rig.settled(flipped).0;
    close(level(&out[1], &one), 0.0, 0.1);
    assert!(power(&out[0]) < 1e-12);
    rig.controls.buses[0].outputs.set(None);
    outputs(&rig, false);
    let out = rig.settled(flipped).0;
    assert!(apart(&out[0], &plain[0]) < 0.2 && level(&out[0], &one) < -10.0);
}

/// Every way from one to another
#[test]
fn nothing_clicks() {
    let tone: Sound = |t| {
        let x = (TAU * (t % 480) as f32 / 480.0).sin() * 0.5;
        [x, x, x, 0.0, x, x, 0.0, 0.0]
    };
    // it goes up by 0.0065 in each sample, and all of it at once by at most three times that
    let steepest = |all: &[Vec<f32>]| {
        let each = all.iter().map(|c| c.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max));
        each.fold(0.0, f32::max)
    };
    for (from, to, mixes) in [(2, 6, [Mix::Everywhere, Mix::Surround]), (6, 2, [Mix::Adaptive, Mix::Plain])] {
        let mut rig = Rig::new(from, to, to);
        let mut all = vec![vec![]; to];
        for mix in [mixes[0], mixes[1], mixes[0], Mix::Plain, mixes[1]] {
            rig.routes().set_mix(0, mix);
            let out = rig.play(tone, 30);
            all.iter_mut().zip(out).for_each(|(all, out)| all.extend(out));
            assert!(power(&all[0][all[0].len() - BLOCK..]) > 1e-3, "{mix:?} is heard");
        }
        rig.controls.inputs[0].level.mute.store(true, Relaxed);
        rig.play(tone, 30);
        rig.controls.inputs[0].level.mute.store(false, Relaxed);
        let back = rig.play(tone, 30);
        assert!(power(&back[0][29 * BLOCK..]) > 1e-3);
        for all in [&all, &back] {
            let all: Vec<_> = all.iter().map(|c| c[40..].to_vec()).collect();
            assert!(steepest(&all) < 0.03, "{from} to {to}: {}", steepest(&all));
        }
    }
    let mut rig = Rig::new(6, 6, 2);
    let mut all = vec![vec![]; 2];
    for adaptive in [false, true, false, true] {
        rig.controls.buses[0].outputs.set_adaptive(adaptive);
        all.iter_mut().zip(rig.play(tone, 30)).for_each(|(all, out)| all.extend(out));
    }
    let all: Vec<_> = all.iter().map(|c| c[40..].to_vec()).collect();
    assert!(steepest(&all) < 0.03, "{}", steepest(&all));
}

#[test]
fn without_a_converter_it_stays_plain() {
    let sides: Sound = |t| [noise(t, 1), noise(t, 2), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let mut rig = Rig::mixed(2, 6, Mix::Surround);
    rig.patch.converter(0, Some(0), None).unwrap();
    let (out, start) = rig.settled(sides);
    assert!(apart(&out[0], &heard(sides, 0, start, out[0].len())) < 1e-4);
    assert_eq!(power(&out[2]), 0.0);
    // nor for widths it isn't made for
    let (out, start) = Rig::mixed(2, 4, Mix::Surround).settled(sides);
    assert!(apart(&out[1], &heard(sides, 1, start, out[1].len())) < 1e-4);
}

#[test]
fn any_block_and_rate_works() {
    let sides: Sound = |t| [noise(t, 1), noise(t, 2), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let mut wanted = Rig::mixed(2, 8, Mix::Surround);
    let wanted = wanted.play(sides, 100);
    for block in [32, 96, 800, 4096] {
        let mut rig = Rig::mixed(2, 8, Mix::Surround);
        rig.block = block;
        let out = rig.play(sides, 48_000 / block);
        // the start fades in by blocks
        for (a, b) in out.iter().zip(&wanted) {
            assert!(apart(&a[24_000..], &b[24_000..]) < 1e-3, "{block}: {}", apart(&a[24_000..], &b[24_000..]));
        }
    }
    for rate in [44_100, 48_000, 88_200, 96_000, 176_400, 192_000] {
        let late = Mix::Surround.delay(2, rate);
        assert!((20.0..24.0).contains(&late), "{late} ms at {rate}");
    }
}

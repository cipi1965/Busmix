//! Makes other numbers of channels of a sound: surround of stereo, and fewer channels without what they have in common
//! cancelling itself. Both look at short pieces of the sound, by frequencies, so what comes out is late.
//!
//! What's in the middle of stereo is found as by Faller ("Multiple-loudspeaker playback of stereo signals"): from how
//! loud and how alike both sides are in each band. What fewer channels get is as loud as by Vilkamo, Kuntz and Füg
//! ("Reduction of spectral artifacts in multichannel downmixing with adaptive phase alignment").

use crate::{CHANNELS, Cell, Frame, Grid};
use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::f32::consts::{FRAC_1_SQRT_2, PI, SQRT_2};
use std::sync::Arc;

/// How a strip's channels become those of a bus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mix {
    /// Added up, as the grid says
    #[default]
    Plain,
    /// The same, for fewer channels, but what they have in common neither cancels itself nor gets too loud
    Adaptive,
    /// For more channels: the same from every speaker. The grid has the level of each, where its row meets its column.
    Everywhere,
    /// For more channels: what both sides have in common is in the centre, and the room around it behind. The grid is
    /// as for the last one.
    Surround,
}

impl Mix {
    pub(crate) const ALL: [Self; 4] = [Self::Plain, Self::Adaptive, Self::Everywhere, Self::Surround];

    pub fn is_up(self) -> bool {
        matches!(self, Self::Everywhere | Self::Surround)
    }
    /// Whether that can be done with these numbers of channels: speakers have names from 6 on.
    pub fn fits(self, from: usize, to: usize) -> bool {
        match self {
            Self::Plain => true,
            Self::Adaptive => from >= 6 && to < from,
            Self::Everywhere | Self::Surround => to >= 6 && from < to,
        }
    }
    /// How late the sound of a strip with so many channels is, in milliseconds
    pub fn delay(self, from: usize, rate: u32) -> f32 {
        let length = match self {
            Self::Adaptive => length(DOWN, rate),
            Self::Surround if from < 6 => length(UP, rate),
            _ => 0,
        };
        1000.0 * length as f32 / rate as f32
    }
    /// The grid if nobody has changed it
    pub fn grid(self, from: usize, to: usize) -> Grid {
        if !self.is_up() {
            return Grid::usual(from, to);
        }
        // a single one is on both sides
        let from = from.max(2);
        let mut grid = Grid::default();
        for j in 0..to.min(CHANNELS) {
            let db = match (self, j) {
                // the other speakers have the bass already
                (_, 3) if from < 6 => {
                    grid.set(j, j, Cell { on: false, db: -10.0 });
                    continue;
                }
                (Self::Surround, _) => 0.0,
                // it gets both sides
                (_, 2) if from < 6 => -6.0,
                (_, 0 | 1) if from == 2 => -3.0,
                (_, 4..) if from == 2 || to == 8 => -3.0,
                _ => 0.0,
            };
            grid.set(j, j, Cell { on: true, db });
        }
        grid
    }
}

/// Levels for fewer channels
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Downmix {
    /// The usual ones
    Film,
    /// Those of ITU-R BS.775: without the bass of the fourth channel, which is only an extra
    Standard,
    /// The centre is louder than the rest
    ClearVoices,
}

impl Downmix {
    pub const ALL: [Self; 3] = [Self::Film, Self::Standard, Self::ClearVoices];

    /// Whether there are such levels for these numbers of channels
    pub fn fits(from: usize, to: usize) -> bool {
        from >= 6 && to < from && [1, 2, 4, 6].contains(&to)
    }
    /// For 6 or 8 channels to fewer
    pub fn grid(self, from: usize, to: usize) -> Grid {
        // front, centre, bass and surround
        let (front, centre, bass, surround) = match self {
            Self::Film => return Grid::usual(from, to),
            Self::Standard => (0.0, -3.0, None, -3.0),
            Self::ClearVoices => (-3.0, 0.0, Some(-9.0), -9.0),
        };
        let mut grid = Grid::default();
        let mut set = |i, j, db| grid.set(i, j, Cell { on: true, db });
        for i in 0..from.min(CHANNELS) {
            let side = i % 2;
            match (i, to) {
                // both sides are in one: what's in both already isn't louder by that
                (0 | 1, 1) => set(i, 0, front - 3.0),
                (2, 1) => set(i, 0, 0.0),
                (3, 1) => bass.into_iter().for_each(|db| set(i, 0, db)),
                (_, 1) => set(i, 0, surround - 3.0),
                (0 | 1, _) => set(i, side, front),
                // with a centre and a bass of its own
                (2, 6..) => set(i, 2, 0.0),
                (3, 6..) => set(i, 3, front),
                (2, _) => (0..2).for_each(|j| set(i, j, centre)),
                (3, _) => bass.into_iter().for_each(|db| (0..2).for_each(|j| set(i, j, db))),
                (_, 2) => set(i, side, surround),
                // with surround channels, which two pairs share
                _ => {
                    let shared = if from == 8 { -3.0 } else { 0.0 };
                    set(i, to - 2 + side, if self == Self::ClearVoices { -9.0 } else { shared });
                }
            }
        }
        grid
    }
}

/// The length of the pieces at 48 kHz: surround needs to tell more frequencies apart
const DOWN: usize = 512;
const UP: usize = 1024;

/// Pieces are about as long in seconds at every rate.
fn length(at_48k: usize, rate: u32) -> usize {
    let times = (rate as f32 / 48_000.0).log2().round().max(0.0);
    at_48k << times as u32
}

/// What a channel of the source has in each of the new ones
pub(crate) type Parts = [[f32; CHANNELS]; CHANNELS];
type Spectrum = Box<[Complex32]>;

/// Converts the sound of one strip on its way to one bus or device. Made outside the audio thread, and it never needs
/// more memory after that.
pub struct Converter {
    rate: u32,
    down: Pieces,
    up: Pieces,
    now: Mix,
    from: usize,
    to: usize,
    /// The last piece that came in, and what's been made of the last ones so far, of each channel
    heard: [Box<[f32]>; CHANNELS],
    made: [Box<[f32]>; CHANNELS],
    /// How many samples have come in since the last piece
    filled: usize,
    /// By frequencies, and room for the calculation
    ins: [Spectrum; CHANNELS],
    outs: [Spectrum; CHANNELS],
    piece: Box<[f32]>,
    room: Spectrum,
    folding: Folding,
    spreading: Spreading,
    bass: [LowPass; 2],
    /// Of the channels from the fifth on
    blurs: [Blur; 4],
}

impl Converter {
    pub fn new(rate: u32) -> Self {
        let (down, up) = (Pieces::new(length(DOWN, rate), 2, rate), Pieces::new(length(UP, rate), 4, rate));
        let most = up.length;
        let samples = || vec![0.0; most].into_boxed_slice();
        let spectrum = || vec![Complex32::default(); most / 2 + 1].into_boxed_slice();
        let room = [&down, &up].into_iter().map(Pieces::room).max().unwrap_or(0);
        Self {
            rate,
            now: Mix::Plain,
            from: 0,
            to: 0,
            heard: std::array::from_fn(|_| samples()),
            made: std::array::from_fn(|_| samples()),
            filled: 0,
            ins: std::array::from_fn(|_| spectrum()),
            outs: std::array::from_fn(|_| spectrum()),
            piece: samples(),
            room: vec![Complex32::default(); room].into(),
            folding: Folding::new(down.bands.len()),
            spreading: Spreading::new(up.bands.len()),
            bass: [LowPass::new(rate); 2],
            blurs: std::array::from_fn(|i| Blur::new(i, rate)),
            down,
            up,
        }
    }

    /// Forgets what was heard, and does this from now on.
    pub(crate) fn start(&mut self, mix: Mix, from: usize, to: usize) {
        (self.now, self.from, self.to, self.filled) = (mix, from, to, 0);
        self.heard.iter_mut().chain(&mut self.made).for_each(|all| all.fill(0.0));
        self.folding.reset();
        self.spreading.reset();
        self.bass = [LowPass::new(self.rate); 2];
        self.blurs.iter_mut().for_each(Blur::reset);
    }

    /// Makes the new channels. `parts` are for fewer of them, `centre` is how much of the middle the centre gets.
    pub(crate) fn run(
        &mut self,
        parts: &Parts,
        centre: f32,
        from: &[Box<[Frame]>],
        to: &mut [Box<[Frame]>],
        frames: usize,
    ) {
        match self.now {
            Mix::Plain => {}
            Mix::Everywhere => self.everywhere(from, to, frames),
            Mix::Surround if self.from >= 6 => self.share(from, to, frames),
            Mix::Adaptive | Mix::Surround => {
                let length = if self.now == Mix::Adaptive { self.down.step } else { self.up.step };
                let mut start = 0;
                while start < frames {
                    let part = start..frames.min(start + length - self.filled);
                    start = part.end;
                    self.pass(from, to, part);
                    if self.filled == length {
                        self.filled = 0;
                        self.convert(parts, centre);
                    }
                }
                if self.now == Mix::Surround {
                    self.finish(to, frames);
                }
            }
        }
    }

    /// Takes samples in, and gives as many that are ready.
    fn pass(&mut self, from: &[Box<[Frame]>], to: &mut [Box<[Frame]>], part: std::ops::Range<usize>) {
        let pieces = if self.now == Mix::Adaptive { &self.down } else { &self.up };
        let (at, count) = (pieces.length - pieces.step + self.filled, part.len());
        for (c, heard) in self.heard.iter_mut().enumerate().take(self.from) {
            let from = &from[c / 2][part.clone()];
            heard[at..at + count].iter_mut().zip(from).for_each(|(x, f)| *x = f[c % 2]);
        }
        for (c, made) in self.made.iter().enumerate().take(self.to) {
            let to = &mut to[c / 2][part.clone()];
            to.iter_mut().zip(&made[self.filled..]).for_each(|(t, x)| t[c % 2] = *x);
        }
        self.filled += count;
    }

    fn convert(&mut self, parts: &Parts, centre: f32) {
        let pieces = if self.now == Mix::Adaptive { &self.down } else { &self.up };
        let (length, step) = (pieces.length, pieces.step);
        for (heard, spectrum) in self.heard.iter_mut().zip(&mut self.ins).take(self.from) {
            pieces.take_apart(heard, &mut self.piece, spectrum, &mut self.room);
            heard.copy_within(step..length, 0);
        }
        if self.now == Mix::Adaptive {
            self.folding.run(pieces, parts, &self.ins[..self.from], &mut self.outs[..self.to]);
        } else {
            self.spreading.run(pieces, centre, &self.ins[..self.from], &mut self.outs);
        }
        for (made, spectrum) in self.made.iter_mut().zip(&mut self.outs).take(self.to) {
            made.copy_within(step..length, 0);
            made[length - step..length].fill(0.0);
            pieces.put_together(spectrum, &mut self.piece, made, &mut self.room);
        }
    }

    /// The bass, and surround that isn't the same as in front.
    fn finish(&mut self, to: &mut [Box<[Frame]>], frames: usize) {
        let [front, middle, behind @ ..] = to else { return };
        for (front, middle) in front[..frames].iter().zip(&mut middle[..frames]) {
            middle[1] = self.low((front[0] + front[1] + SQRT_2 * middle[0]) / 2.0);
        }
        let own = self.from == 4;
        // two pairs share it
        let gain = if behind.len() > 1 { FRAC_1_SQRT_2 } else { 1.0 };
        for (n, pair) in behind.iter_mut().enumerate() {
            for (side, blur) in self.blurs[2 * n..][..2].iter_mut().enumerate() {
                let delay = if own { 1 } else { blur.delay };
                for frame in &mut pair[..frames] {
                    let x = frame[side] * gain;
                    frame[side] = if own && n == 0 { x } else { blur.run(x, delay) };
                }
            }
        }
    }

    /// From 6 channels: two pairs share the surround.
    fn share(&mut self, from: &[Box<[Frame]>], to: &mut [Box<[Frame]>], frames: usize) {
        for (from, to) in from.iter().zip(to.iter_mut()) {
            to[..frames].copy_from_slice(&from[..frames]);
        }
        let [.., side, back] = to else { return };
        for (side, back) in side[..frames].iter_mut().zip(&mut back[..frames]) {
            *side = side.map(|x| x * FRAC_1_SQRT_2);
            *back = [self.blurs[2].run(side[0], 1), self.blurs[3].run(side[1], 1)];
        }
    }

    fn everywhere(&mut self, from: &[Box<[Frame]>], to: &mut [Box<[Frame]>], frames: usize) {
        for (n, to) in to.iter_mut().enumerate() {
            let pair = match (self.from, n) {
                (6, _) => n.min(2),
                // the middle is next
                (_, 1) => continue,
                (4, 2..) => 1,
                _ => 0,
            };
            to[..frames].copy_from_slice(&from[pair][..frames]);
        }
        if self.from < 6 {
            for (middle, front) in to[1][..frames].iter_mut().zip(&from[0][..frames]) {
                let both = front[0] + front[1];
                *middle = [both, self.low(both / 2.0)];
            }
        }
    }

    fn low(&mut self, x: f32) -> f32 {
        let [first, second] = &mut self.bass;
        second.run(first.run(x))
    }
}

/// Takes sound apart into frequencies, in pieces that overlap, and puts it together again.
struct Pieces {
    length: usize,
    /// From one piece to the next
    step: usize,
    window: Box<[f32]>,
    forth: Arc<dyn RealToComplex<f32>>,
    back: Arc<dyn ComplexToReal<f32>>,
    /// The first frequency of each band, and the end of the last
    bands: Box<[usize]>,
    /// For each frequency the band whose middle is below it, and how far it is on the way to the next one
    between: Box<[(u16, f32)]>,
    /// How much averages over time keep from one piece to the next
    keep: f32,
}

impl Pieces {
    /// What's measured is an average of about this time.
    const SECONDS: f32 = 0.06;

    fn new(length: usize, overlap: usize, rate: u32) -> Self {
        let mut planner = RealFftPlanner::new();
        let step = length / overlap;
        let bins = length / 2 + 1;
        // wider towards the top, as ears have them
        let mut bands = vec![0];
        while let Some(start) = bands.last().copied().filter(|s| *s < bins) {
            let end = start + (start / 6).max(2);
            bands.push(if end + 1 >= bins { bins } else { end });
        }
        let middle = |b: usize| (bands[b] + bands[b + 1] - 1) as f32 / 2.0;
        let last = bands.len() - 2;
        let between = (0..bins).map(|k| {
            let k = k as f32;
            let below = (0..=last).rev().find(|b| middle(*b) <= k);
            match below {
                Some(b) if b < last => (b as u16, (k - middle(b)) / (middle(b + 1) - middle(b))),
                Some(_) => (last as u16 - 1, 1.0),
                None => (0, 0.0),
            }
        });
        Self {
            length,
            step,
            window: (0..length).map(|i| (PI * i as f32 / length as f32).sin()).collect(),
            forth: planner.plan_fft_forward(length),
            back: planner.plan_fft_inverse(length),
            between: between.collect(),
            keep: (-(step as f32) / (Self::SECONDS * rate as f32)).exp(),
            bands: bands.into(),
        }
    }
    fn room(&self) -> usize {
        self.forth.get_scratch_len().max(self.back.get_scratch_len())
    }

    fn take_apart(&self, heard: &[f32], piece: &mut [f32], to: &mut [Complex32], room: &mut [Complex32]) {
        let piece = &mut piece[..self.length];
        piece.iter_mut().zip(heard).zip(&self.window).for_each(|((p, x), w)| *p = x * w);
        // it only fails with other lengths than it was made for
        let _ = self.forth.process_with_scratch(piece, &mut to[..self.length / 2 + 1], room);
    }
    fn put_together(&self, from: &mut [Complex32], piece: &mut [f32], to: &mut [f32], room: &mut [Complex32]) {
        let (from, piece) = (&mut from[..self.length / 2 + 1], &mut piece[..self.length]);
        // these have no phase
        (from[0].im, from[self.length / 2].im) = (0.0, 0.0);
        let _ = self.back.process_with_scratch(from, piece, room);
        let scale = 2.0 * self.step as f32 / (self.length * self.length) as f32;
        to.iter_mut().zip(piece).zip(&self.window).for_each(|((t, p), w)| *t += *p * w * scale);
    }

    fn bands(&self) -> impl Iterator<Item = (usize, std::ops::Range<usize>)> {
        self.bands.windows(2).map(|b| b[0]..b[1]).enumerate()
    }
    /// Goes on with an average.
    fn average(&self, average: &mut f32, new: f32) {
        *average = new + (*average - new) * self.keep;
        // numbers near zero take processors long
        if average.abs() < 1e-20 {
            *average = 0.0;
        }
    }
    /// Something known for each band, at each frequency
    fn smooth<'a, T>(&'a self, values: &'a [T]) -> impl Iterator<Item = T> + 'a
    where
        T: Copy + std::ops::Mul<f32, Output = T> + std::ops::Add<Output = T>,
    {
        self.between.iter().map(|(b, part)| values[*b as usize] * (1.0 - part) + values[*b as usize + 1] * *part)
    }
}

fn power(spectrum: &[Complex32]) -> f32 {
    spectrum.iter().map(|x| x.norm_sqr()).sum()
}
/// How much two have in common, and how far `a` is ahead of `b`
fn common(a: &[Complex32], b: &[Complex32]) -> Complex32 {
    a.iter().zip(b).map(|(a, b)| a * b.conj()).sum()
}

/// Fewer channels: what would cancel itself is turned first, and then each band gets as loud as its parts are together.
struct Folding {
    /// For each channel, its power in each band
    powers: Vec<[f32; CHANNELS]>,
    /// For each new channel, and each band
    folds: Box<[[Fold; CHANNELS]]>,
    /// Room for one new channel
    turns: Box<[Complex32]>,
    gains: Box<[f32]>,
}

#[derive(Clone, Copy)]
struct Fold {
    /// What each channel has in common with those before it, and how loud those are
    common: [Complex32; CHANNELS],
    before: [f32; CHANNELS],
    /// How far each is turned
    angles: [f32; CHANNELS],
    /// How loud all are together
    sum: f32,
}

const STILL: Fold =
    Fold { common: [Complex32::new(0.0, 0.0); CHANNELS], before: [0.0; CHANNELS], angles: [0.0; CHANNELS], sum: 0.0 };

impl Folding {
    fn new(bands: usize) -> Self {
        Self {
            powers: vec![[0.0; CHANNELS]; bands],
            folds: vec![[STILL; CHANNELS]; bands].into(),
            turns: vec![Complex32::new(1.0, 0.0); bands].into(),
            gains: vec![1.0; bands].into(),
        }
    }
    fn reset(&mut self) {
        self.powers.fill([0.0; CHANNELS]);
        self.folds.fill([STILL; CHANNELS]);
    }

    fn run(&mut self, pieces: &Pieces, parts: &Parts, ins: &[Spectrum], outs: &mut [Spectrum]) {
        for (b, band) in pieces.bands() {
            for (power_of, from) in self.powers[b].iter_mut().zip(ins) {
                pieces.average(power_of, power(&from[band.clone()]));
            }
        }
        for (j, out) in outs.iter_mut().enumerate() {
            let out = &mut out[..pieces.length / 2 + 1];
            out.fill(Complex32::default());
            let gain = |i: usize| parts[i][j];
            let several = (0..ins.len()).filter(|i| gain(*i) != 0.0).count() > 1;
            // what several new channels get keeps its place between them, and so does the first
            let stays = |i: usize| (0..i).all(|i| gain(i) == 0.0) || parts[i].iter().filter(|g| **g != 0.0).count() > 1;
            let heard =
                |turned: bool| ins.iter().enumerate().filter(move |(i, _)| gain(*i) != 0.0 && stays(*i) != turned);
            for (i, from) in heard(false) {
                out.iter_mut().zip(from.iter()).for_each(|(y, x)| *y += x * gain(i));
            }
            for (i, from) in heard(true) {
                for (b, band) in pieces.bands() {
                    let fold = &mut self.folds[b][j];
                    let (now, before) = (common(&from[band.clone()], &out[band.clone()]), power(&out[band]));
                    pieces.average(&mut fold.common[i].re, now.re);
                    pieces.average(&mut fold.common[i].im, now.im);
                    pieces.average(&mut fold.before[i], before);
                    let both = fold.before[i] * self.powers[b][i];
                    // only what's nearly the same can cancel itself
                    let alike = if both > 0.0 { fold.common[i].norm_sqr() / both } else { 0.0 };
                    let much = ((alike - 0.3) / 0.5).clamp(0.0, 1.0);
                    // near half a turn, it goes on the way round it was
                    let (last, angle) = (fold.angles[i], fold.common[i].arg());
                    let mut angle = last + (angle - last + PI).rem_euclid(2.0 * PI) - PI;
                    if angle.abs() > 1.5 * PI {
                        angle -= 2.0 * PI * angle.signum();
                    }
                    fold.angles[i] = angle;
                    self.turns[b] = Complex32::from_polar(1.0, -angle * much);
                }
                let turns = pieces.smooth(&self.turns);
                out.iter_mut().zip(from.iter()).zip(turns).for_each(|((y, x), turn)| *y += x * turn * gain(i));
            }
            if !several {
                continue;
            }
            for (b, band) in pieces.bands() {
                let sum = &mut self.folds[b][j].sum;
                pieces.average(sum, power(&out[band]));
                let wanted: f32 = self.powers[b].iter().enumerate().map(|(i, p)| p * gain(i) * gain(i)).sum();
                // what's different is sometimes a little louder or quieter together, by chance
                let more = if wanted > 0.0 { *sum / wanted - 1.0 } else { 0.0 };
                let more = more.signum() * (more.abs() - 0.25).max(0.0);
                self.gains[b] = (1.0 + more).clamp(0.25, 4.0).sqrt().recip();
            }
            out.iter_mut().zip(pieces.smooth(&self.gains)).for_each(|(y, gain)| *y *= gain);
        }
    }
}

/// More channels out of two sides: the middle goes to the centre, and half of the room around it behind.
struct Spreading {
    /// For each band how loud both sides are, and what they have in common
    powers: Box<[[f32; 2]]>,
    common: Box<[Complex32]>,
    ways: Box<[Way]>,
}

/// What becomes of both sides
#[derive(Clone, Copy, Default)]
struct Way {
    /// What the centre gets of each side. The sides lose it, so that a downmix is as the original.
    centre: [f32; 2],
    /// How much of the rest stays in front, and how much goes behind
    front: [f32; 2],
    behind: [f32; 2],
}

impl std::ops::Mul<f32> for Way {
    type Output = Self;
    fn mul(self, by: f32) -> Self {
        let all = |x: [f32; 2]| x.map(|x| x * by);
        Self { centre: all(self.centre), front: all(self.front), behind: all(self.behind) }
    }
}
impl std::ops::Add for Way {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        let all = |a: [f32; 2], b: [f32; 2]| [a[0] + b[0], a[1] + b[1]];
        Self {
            centre: all(self.centre, other.centre),
            front: all(self.front, other.front),
            behind: all(self.behind, other.behind),
        }
    }
}

impl Way {
    fn new([left, right]: [f32; 2], common: Complex32, centre: f32) -> Self {
        let alike = common.norm();
        // both sides have as much of the room, and nothing of it in common
        let room = (left + right - ((left - right).powi(2) + 4.0 * alike * alike).sqrt()).max(0.0) / 2.0;
        let (a, b) = ((left - room).max(0.0).sqrt(), (right - room).max(0.0).sqrt());
        let all = a * a + b * b;
        // what's in the middle is in both at the same time
        let same = if alike > 0.0 { (common.re / alike).max(0.0) } else { 0.0 };
        let middle = if all > 0.0 { centre * same * a.min(b) / all } else { 0.0 };
        let [p, q] = [middle * a, middle * b];
        // what's left of the sides, and how much of that is the room
        let rest = [
            (1.0 - p).powi(2) * left + q * q * right - 2.0 * (1.0 - p) * q * common.re,
            (1.0 - q).powi(2) * right + p * p * left - 2.0 * (1.0 - q) * p * common.re,
        ];
        // half of it goes behind. The centre has taken some with the middle, so that can be most of what's left.
        let share = rest.map(|rest| if rest > 0.0 { (0.5 * room / rest).min(0.75) } else { 0.0 });
        Self { centre: [p, q], front: share.map(|s| (1.0 - s).sqrt()), behind: share.map(f32::sqrt) }
    }
}

impl Spreading {
    fn new(bands: usize) -> Self {
        Self {
            powers: vec![[0.0; 2]; bands].into(),
            common: vec![Complex32::default(); bands].into(),
            ways: vec![Way::default(); bands].into(),
        }
    }
    fn reset(&mut self) {
        self.powers.fill([0.0; 2]);
        self.common.fill(Complex32::default());
    }

    /// `ins` are both sides, and maybe a surround of their own. The bass isn't made here.
    fn run(&mut self, pieces: &Pieces, centre: f32, ins: &[Spectrum], outs: &mut [Spectrum; CHANNELS]) {
        let [left, right, own @ ..] = ins else { return };
        for (b, band) in pieces.bands() {
            let sides = [&left[band.clone()], &right[band]];
            self.powers[b].iter_mut().zip(sides).for_each(|(p, side)| pieces.average(p, power(side)));
            let now = common(sides[0], sides[1]);
            pieces.average(&mut self.common[b].re, now.re);
            pieces.average(&mut self.common[b].im, now.im);
            self.ways[b] = Way::new(self.powers[b], self.common[b], centre);
            if !own.is_empty() {
                (self.ways[b].front, self.ways[b].behind) = ([1.0; 2], [0.0; 2]);
            }
        }
        let [l, r, c, bass, side_l, side_r, back_l, back_r] = outs;
        bass.fill(Complex32::default());
        for (k, way) in pieces.smooth(&self.ways).enumerate() {
            let middle = left[k] * way.centre[0] + right[k] * way.centre[1];
            let rest = [left[k] - middle, right[k] - middle];
            (l[k], r[k], c[k]) = (rest[0] * way.front[0], rest[1] * way.front[1], middle * SQRT_2);
            (side_l[k], side_r[k]) = (rest[0] * way.behind[0], rest[1] * way.behind[1]);
        }
        if let [own_l, own_r] = own {
            side_l.copy_from_slice(own_l);
            side_r.copy_from_slice(own_r);
        }
        back_l.copy_from_slice(side_l);
        back_r.copy_from_slice(side_r);
    }
}

/// Lets what's below 120 Hz through, 12 dB per octave
#[derive(Clone, Copy)]
struct LowPass {
    b: f32,
    a: [f32; 2],
    state: [f32; 2],
}

impl LowPass {
    fn new(rate: u32) -> Self {
        let w = 2.0 * PI * 120.0 / rate as f32;
        let alpha = w.sin() * FRAC_1_SQRT_2;
        let a0 = 1.0 + alpha;
        Self { b: (1.0 - w.cos()) / 2.0 / a0, a: [-2.0 * w.cos() / a0, (1.0 - alpha) / a0], state: [0.0; 2] }
    }
    fn run(&mut self, x: f32) -> f32 {
        let y = self.b * x + self.state[0];
        self.state = [2.0 * self.b * x - self.a[0] * y + self.state[1], self.b * x - self.a[1] * y];
        self.state = self.state.map(|s| if s.abs() < 1e-15 { 0.0 } else { s });
        y
    }
}

/// Makes a sound unlike itself, each channel in another way, without changing how loud its frequencies are: so it
/// isn't heard as one with the same sound from another speaker. It can also be late, so that what's in front is heard
/// there first.
struct Blur {
    delay: usize,
    line: Box<[f32]>,
    at: usize,
    passes: [AllPass; 3],
}

impl Blur {
    fn new(channel: usize, rate: u32) -> Self {
        // no two have a common divisor, so that their echoes don't meet
        const TIMES: [[usize; 3]; 4] = [[61, 149, 307], [71, 167, 283], [83, 131, 331], [97, 113, 353]];
        let samples = |at_48k: usize| (at_48k as f32 * rate as f32 / 48_000.0).round().max(1.0) as usize;
        let delay = samples(480);
        let passes = TIMES[channel].map(|t| AllPass { line: vec![0.0; samples(t)].into(), at: 0 });
        Self { delay, line: vec![0.0; delay].into(), at: 0, passes }
    }
    fn reset(&mut self) {
        self.line.fill(0.0);
        self.passes.iter_mut().for_each(|p| p.line.fill(0.0));
    }
    /// A delay of 1 is none.
    fn run(&mut self, x: f32, delay: usize) -> f32 {
        let late = if delay > 1 {
            self.at = (self.at + 1) % delay;
            std::mem::replace(&mut self.line[self.at], x)
        } else {
            x
        };
        self.passes.iter_mut().fold(late, |x, pass| pass.run(x))
    }
}

struct AllPass {
    line: Box<[f32]>,
    at: usize,
}

impl AllPass {
    fn run(&mut self, x: f32) -> f32 {
        const G: f32 = 0.5;
        let old = self.line[self.at];
        let new = x + G * old;
        self.line[self.at] = if new.abs() < 1e-15 { 0.0 } else { new };
        self.at = (self.at + 1) % self.line.len();
        old - G * new
    }
}

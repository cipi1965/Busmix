use crate::convert::{Converter, Mix, Parts};
use crate::detour::Detoured;
use crate::duck::{Ducked, Heard, listen};
use crate::effects::{Chain, Limiting};
use crate::grid::{Gains, Grid};
use crate::insert::{Insert, Inserted};
use crate::lag::Line;
use crate::loudness::{Weighing, all_weighing};
use crate::matrix::{Crossed, Fold, Folded};
use crate::shared::{Drain, Feed, Output, Supply};
use crate::tap::{Tap, add_part};
use crate::{
    BUSES, CHANNELS, Controls, DEVICE_PAIRS, FEEDS, Frame, INPUTS, OUTPUTS, PAIRS, Receiver, SOURCES, STRIPS, Sender,
    Spot,
};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// A bus can go to several outputs at once: a device or a microphone, music programs, two kinds of networks, and a file
const TAPS: usize = 5 * BUSES;

/// The largest block any device asks for at once. Links must see each block whole, or their timing is off.
pub const MAX_BLOCK: usize = 4096;
/// Gains move in steps this long, with a straight line in between.
pub(crate) const RAMP: usize = 32;
const RAMP_SECONDS: f32 = 0.005;

enum Change {
    Feed(usize, Option<Feed>),
    Source(usize, Option<(usize, usize, Tap)>),
    Output(usize, Option<Output>),
    Bus(usize, Option<(usize, Tap)>),
    /// For the way from a strip to a bus, or to a bus's device: as in [`way`]
    Converter(usize, Option<Box<Converter>>),
    /// Of a bus
    Line(usize, Option<Box<Line>>),
    /// Inputs, then buses
    Insert(usize, Option<Box<dyn Insert>>),
    /// Where the sound of those goes out, and where it comes back
    Out(usize, Option<(usize, Tap)>),
    Back(usize, Option<(usize, Tap)>),
}

/// A device's end of a link that the engine no longer uses. Drop it anywhere but on an audio thread.
pub struct Disconnected(#[allow(dead_code)] Change);

/// Connects devices to a running engine.
pub struct Patch {
    changes: rtrb::Producer<Change>,
    returned: rtrb::Consumer<Change>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PatchError {
    /// The engine hasn't taken up earlier changes: it isn't running.
    Busy,
    NoSuchSlot,
}

impl Patch {
    /// Sets where sound comes from: a device or an application, with all its channels.
    pub fn feed(&mut self, index: usize, from: Option<Receiver>) -> Result<(), PatchError> {
        self.send(index < FEEDS, Change::Feed(index, from.map(Feed::Link)))
    }
    /// The same for one that follows the engine's clock.
    pub fn supply(&mut self, index: usize, from: Box<dyn Supply>) -> Result<(), PatchError> {
        self.send(index < FEEDS, Change::Feed(index, Some(Feed::Shared(from, 0))))
    }
    /// Sets the input a source is mixed into, the feed it's from, and which of its channels.
    pub fn source(&mut self, index: usize, to: Option<(usize, usize, Tap)>) -> Result<(), PatchError> {
        let valid = index < SOURCES && to.is_none_or(|(input, feed, _)| input < INPUTS && feed < FEEDS);
        self.send(valid, Change::Source(index, to))
    }
    /// Sets where the sound of an output goes, unless it's the master.
    pub fn output(&mut self, index: usize, to: Option<Sender>) -> Result<(), PatchError> {
        self.send(index < OUTPUTS, Change::Output(index, to.map(Output::Link)))
    }
    /// The same for one that follows the engine's clock.
    pub fn drain(&mut self, index: usize, to: Box<dyn Drain>) -> Result<(), PatchError> {
        self.send(index < OUTPUTS, Change::Output(index, Some(Output::Shared(to))))
    }
    /// Sets the output a bus goes to, and which of its channels. Several can go to the same. With `index` + [`BUSES`]
    /// or a few times that, it's another output of the bus.
    pub fn bus(&mut self, index: usize, to: Option<(usize, Tap)>) -> Result<(), PatchError> {
        let valid = index < TAPS && to.is_none_or(|(output, _)| output < OUTPUTS);
        self.send(valid, Change::Bus(index, to))
    }
    /// Gives the way from a strip to a bus what it needs to make other channels, or takes that back: inputs come first,
    /// then buses. Without a bus, it's the way from a bus to its device. To be taken back only when it isn't in use.
    pub fn converter(
        &mut self,
        strip: usize,
        bus: Option<usize>,
        converter: Option<Box<Converter>>,
    ) -> Result<(), PatchError> {
        let valid = strip < STRIPS && bus.map_or(strip >= INPUTS, |b| b < BUSES);
        self.send(valid, Change::Converter(way(strip, bus), converter))
    }
    /// Gives a bus what it needs to play later, or takes that back. To be taken back only when it isn't in use.
    pub fn line(&mut self, bus: usize, line: Option<Box<Line>>) -> Result<(), PatchError> {
        self.send(bus < BUSES, Change::Line(bus, line))
    }
    /// Sets what an input's sound goes through, after its effects. Not while it has more than 2 channels.
    pub fn input_insert(&mut self, index: usize, insert: Option<Box<dyn Insert>>) -> Result<(), PatchError> {
        self.send(index < INPUTS, Change::Insert(index, insert))
    }
    /// Sets what a bus's sound goes through, before its fader. Not while it has more than 2 channels.
    pub fn bus_insert(&mut self, index: usize, insert: Option<Box<dyn Insert>>) -> Result<(), PatchError> {
        self.send(index < BUSES, Change::Insert(INPUTS + index, insert))
    }
    /// Sets the output that a strip's sound goes out to before its plugins, and which of its channels: inputs come first,
    /// then buses. Not while it has more than 2 channels.
    pub fn detour_out(&mut self, strip: usize, to: Option<(usize, Tap)>) -> Result<(), PatchError> {
        let valid = strip < STRIPS && to.is_none_or(|(output, _)| output < OUTPUTS);
        self.send(valid, Change::Out(strip, to))
    }
    /// Sets the feed it comes back from. Without one, or while that has nothing, nothing can come back.
    pub fn detour_back(&mut self, strip: usize, from: Option<(usize, Tap)>) -> Result<(), PatchError> {
        let valid = strip < STRIPS && from.is_none_or(|(feed, _)| feed < FEEDS);
        self.send(valid, Change::Back(strip, from))
    }
    fn send(&mut self, valid: bool, change: Change) -> Result<(), PatchError> {
        while self.returned.pop().is_ok() {}
        if !valid {
            return Err(PatchError::NoSuchSlot);
        }
        self.changes.push(change).map_err(|_| PatchError::Busy)
    }
    /// What the engine has finished with. Also freed by the next change.
    pub fn collect(&mut self) -> Option<Disconnected> {
        self.returned.pop().ok().map(Disconnected)
    }
}

/// Which one this is of all ways from strips to buses and devices
fn way(strip: usize, bus: Option<usize>) -> usize {
    strip * (BUSES + 1) + bus.unwrap_or(BUSES)
}

/// A buffer for each pair of a strip
type Wide = [Box<[Frame]>; PAIRS];
/// How much of each channel of a strip is in each of a bus now, on its way to what the controls say
type Mixed = [[f32; CHANNELS]; CHANNELS];

pub struct Engine {
    controls: Arc<Controls>,
    changes: rtrb::Consumer<Change>,
    returned: rtrb::Producer<Change>,
    feeds: Box<[Option<Feed>]>,
    sources: Box<[Option<(usize, usize, Tap)>]>,
    /// The sources of each feed, a bit each
    members: Box<[u128]>,
    source_gains: [f32; SOURCES],
    /// The feeds that sources are on their way out of, as they have another one now, and how much of them is still heard
    leaving: Box<[Option<Leaving>]>,
    /// The sources that leave each feed, a bit each
    leavers: Box<[u128]>,
    /// Of the inputs, then of the buses: their ways out and back, with the output and the feed
    detours: Box<[Detoured]>,
    outs: Box<[Option<(usize, Tap)>]>,
    backs: Box<[Option<(usize, Tap)>]>,
    /// The strips that each feed comes back to, a bit each
    returns: Box<[u128]>,
    /// Of the inputs, then of the buses
    effects: Box<[Chain]>,
    limiters: Box<[Limiting]>,
    lines: Box<[Option<Box<Line>>]>,
    /// Of the inputs, then of the buses: how loud they are to people
    weighing: Box<[Weighing]>,
    /// Of the inputs, then of the buses
    ducks: Box<[Ducked]>,
    /// How loud the inputs are for those
    heard: Box<[Heard]>,
    outputs: Box<[Option<Output>]>,
    /// The first output of each bus, then the second
    taps: Box<[Option<(usize, Tap)>]>,
    /// The matrix of each bus's first output
    crossed: Box<[Crossed]>,
    folded: Box<[Folded]>,
    /// As in [`way`]
    converters: Box<[Option<Box<Converter>>]>,
    /// What those make
    wide: Box<Wide>,
    rate: u32,
    smoothing: f32,
    gains: Gains,
    /// What there is of each strip: inputs, then buses
    strips: Box<[Strip]>,
    bus_gains: [f32; BUSES],
    /// What the buses' devices do of that, before and after this block: all who get the sound elsewhere need it too
    device_gains: [(f32, f32); BUSES],
    was_open: u64,
    /// The pairs of a feed, one after the other
    feed: Box<[Frame]>,
    inputs: Box<[Wide]>,
    mix: Box<[Wide]>,
    /// The pairs of each frame for an output
    out: Box<[Frame]>,
}

/// The input, the feed and the channels a source had, and its gain
type Leaving = (usize, usize, Tap, f32);

struct Strip {
    insert: Inserted,
    /// Its channels in the last block, and how many pairs those are
    channels: usize,
    pairs: usize,
    /// The buses it's in, though it may be on its way out of some
    sounding: u64,
    /// For each bus
    sends: Box<[Mixed]>,
    mixes: [Mix; BUSES],
}

impl Strip {
    /// Jumps to silence.
    fn reset(&mut self) {
        self.insert.reset();
        bits(std::mem::take(&mut self.sounding)).for_each(|b| self.sends[b] = Default::default());
    }
}

pub fn engine(rate: u32, controls: Arc<Controls>) -> (Engine, Patch) {
    const CHANGES: usize = 2 * (FEEDS + SOURCES + INPUTS + OUTPUTS + TAPS + 2 * BUSES + 3 * STRIPS);
    let (change, changes) = rtrb::RingBuffer::new(CHANGES);
    // room for everything that can be on its way back
    let (returned, collect) = rtrb::RingBuffer::new(2 * CHANGES);
    // only what's used of them takes memory
    let block = |pairs| -> Box<[Frame]> { vec![[0.0; 2]; MAX_BLOCK * pairs].into() };
    let strip = || Strip {
        insert: Inserted::default(),
        channels: 0,
        pairs: 0,
        sounding: 0,
        sends: silent_sends(),
        mixes: [Mix::Plain; BUSES],
    };
    let engine = Engine {
        controls,
        changes,
        returned,
        feeds: (0..FEEDS).map(|_| None).collect(),
        sources: vec![None; SOURCES].into(),
        members: vec![0; FEEDS].into(),
        source_gains: [0.0; SOURCES],
        leaving: vec![None; SOURCES].into(),
        leavers: vec![0; FEEDS].into(),
        detours: (0..STRIPS).map(|_| Detoured::new()).collect(),
        outs: vec![None; STRIPS].into(),
        backs: vec![None; STRIPS].into(),
        returns: vec![0; FEEDS].into(),
        effects: (0..STRIPS).map(|i| Chain::new(rate, i)).collect(),
        limiters: (0..BUSES).map(|_| Limiting::new(rate)).collect(),
        lines: (0..BUSES).map(|_| None).collect(),
        weighing: all_weighing(rate),
        ducks: (0..STRIPS).map(|_| Ducked::new(rate)).collect(),
        heard: vec![[0.0; MAX_BLOCK / RAMP]; INPUTS].into(),
        outputs: (0..OUTPUTS).map(|_| None).collect(),
        taps: vec![None; TAPS].into(),
        crossed: (0..BUSES).map(|_| Crossed::new()).collect(),
        folded: (0..BUSES).map(|_| Folded::new()).collect(),
        converters: (0..STRIPS * (BUSES + 1)).map(|_| None).collect(),
        wide: Box::new(std::array::from_fn(|_| block(1))),
        rate,
        smoothing: 1.0 - (-(RAMP as f32) / (RAMP_SECONDS * rate as f32)).exp(),
        gains: Gains::new(),
        strips: (0..INPUTS + BUSES).map(|_| strip()).collect(),
        bus_gains: [1.0; BUSES],
        device_gains: [(1.0, 1.0); BUSES],
        was_open: 0,
        feed: block(DEVICE_PAIRS),
        inputs: (0..INPUTS).map(|_| std::array::from_fn(|_| block(1))).collect(),
        mix: (0..BUSES).map(|_| std::array::from_fn(|_| block(1))).collect(),
        out: block(DEVICE_PAIRS),
    };
    (engine, Patch { changes: change, returned: collect })
}

fn silent_sends() -> Box<[Mixed]> {
    vec![[[0.0; CHANNELS]; CHANNELS]; BUSES].into()
}

/// The numbers of the bits that are set.
pub(crate) fn bits(mut set: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let bit = (set != 0).then(|| set.trailing_zeros() as usize)?;
        set &= set - 1;
        Some(bit)
    })
}

pub(crate) fn peaks(frames: &[Frame]) -> Frame {
    frames.iter().fold([0.0; 2], |p, f| [p[0].max(f[0].abs()), p[1].max(f[1].abs())])
}

impl Engine {
    /// Mixes the next frames, needed at `now_ns`. `out` gets what goes to the output `master`, or silence without one. It
    /// has so many pairs; those of each frame come one after the other.
    pub fn render(&mut self, master: Option<usize>, out: &mut [Frame], pairs: usize, now_ns: u64) {
        self.take_changes();
        self.effects[0].prepare();
        for block in out.chunks_mut(MAX_BLOCK * pairs) {
            block.fill([0.0; 2]);
            self.block(block.len() / pairs, now_ns, master.map(|master| (master, &mut *block, pairs)));
        }
    }
    /// Links get ready for blocks of so many frames.
    pub(crate) fn make_room(&mut self, frames: u32) {
        for output in self.outputs.iter().flatten() {
            if let Output::Link(sender) = output {
                sender.make_room(frames);
            }
        }
        for feed in self.feeds.iter_mut().flatten() {
            if let Feed::Link(receiver) = feed {
                receiver.make_room(frames);
            }
        }
    }
    /// From now on, blocks have so many frames. Links that had room for much larger ones keep some of it: with too much
    /// less at once, they'd have to jump.
    pub(crate) fn forget_blocks(&mut self, now: u32) {
        for output in self.outputs.iter().flatten() {
            if let Output::Link(sender) = output {
                sender.forget_blocks(now);
            }
        }
        for feed in self.feeds.iter_mut().flatten() {
            if let Feed::Link(receiver) = feed {
                receiver.forget_blocks(now);
            }
        }
    }

    fn take_changes(&mut self) {
        // only take what can be handed back, so nothing is ever freed here
        while !self.returned.is_full() {
            let Ok(change) = self.changes.pop() else {
                return;
            };
            let old = match change {
                Change::Feed(i, new) => {
                    let old = Change::Feed(i, std::mem::replace(&mut self.feeds[i], new));
                    for n in 0..SOURCES {
                        if self.leavers[i] & 1 << n != 0 {
                            self.leaving[n] = None;
                        }
                    }
                    self.leavers[i] = 0;
                    self.use_pairs(i);
                    old
                }
                Change::Source(i, new) => {
                    let old = std::mem::replace(&mut self.sources[i], new);
                    let moves = |(input, feed, _): &(usize, usize, Tap)| {
                        new.is_some_and(|n| n.0 == *input && n.1 != *feed) && self.feeds[*feed].is_some()
                    };
                    let moves = old.filter(moves);
                    if let Some((_, feed, _, _)) = self.leaving[i].take() {
                        self.leavers[feed] &= !(1 << i);
                    }
                    if let Some((input, feed, tap)) = moves {
                        self.leaving[i] = Some((input, feed, tap, self.source_gains[i]));
                        self.leavers[feed] |= 1 << i;
                    }
                    if let Some((_, feed, _)) = old {
                        self.members[feed] &= !(1 << i);
                        self.use_pairs(feed);
                    }
                    if let Some((_, feed, _)) = new {
                        self.members[feed] |= 1 << i;
                        self.use_pairs(feed);
                        // jump: it wasn't heard before
                        self.source_gains[i] = if moves.is_some() { 0.0 } else { self.controls.sources[i].target() };
                    }
                    Change::Source(i, old)
                }
                Change::Output(i, new) => Change::Output(i, std::mem::replace(&mut self.outputs[i], new)),
                Change::Bus(i, new) => {
                    let same = self.taps[i].map(|t| t.0) == new.map(|t| t.0);
                    if let Some(crossed) = self.crossed.get_mut(i).filter(|_| !same) {
                        crossed.restart();
                    }
                    Change::Bus(i, std::mem::replace(&mut self.taps[i], new))
                }
                Change::Converter(i, new) => Change::Converter(i, std::mem::replace(&mut self.converters[i], new)),
                Change::Line(i, new) => Change::Line(i, std::mem::replace(&mut self.lines[i], new)),
                Change::Insert(i, new) => Change::Insert(i, self.strips[i].insert.replace(new)),
                Change::Out(i, new) => Change::Out(i, std::mem::replace(&mut self.outs[i], new)),
                Change::Back(i, new) => {
                    let old = std::mem::replace(&mut self.backs[i], new);
                    if let Some((feed, _)) = old {
                        self.returns[feed] &= !(1 << i);
                        self.use_pairs(feed);
                    }
                    if let Some((feed, _)) = new {
                        self.returns[feed] |= 1 << i;
                        self.use_pairs(feed);
                    }
                    Change::Back(i, old)
                }
            };
            let _ = self.returned.push(old);
        }
    }

    /// Tells a feed which of its pairs the sources want.
    fn use_pairs(&mut self, feed: usize) {
        if let Some(from) = &mut self.feeds[feed] {
            let taps = self.sources.iter().flatten().filter(|s| s.1 == feed).map(|s| s.2.used);
            let leaving = self.leaving.iter().flatten().filter(|s| s.1 == feed).map(|s| s.2.used);
            let backs = self.backs.iter().flatten().filter(|b| b.0 == feed);
            *from.used() = taps.chain(leaving).chain(backs.map(|b| b.1.used)).fold(0, |used, u| used | u);
        }
    }

    /// Mixes the sources of all feeds into their inputs, and takes what comes back to strips. Returns the inputs that have any, a bit each.
    fn take_feeds(&mut self, frames: usize, now_ns: u64) -> u64 {
        let controls = &*self.controls;
        let mut live = 0u64;
        self.detours.iter_mut().for_each(Detoured::begin);
        let all = self.feeds.iter_mut().zip(&self.members).zip(&self.returns).zip(&mut self.leavers);
        for (((from, members), returns), leavers) in all {
            let needed = *members != 0 || *returns != 0 || *leavers != 0;
            let Some(from) = from.as_mut().filter(|_| needed) else { continue };
            let (pairs, used) = (from.pairs(), *from.used());
            let feed = &mut self.feed;
            from.run(frames, now_ns, feed, MAX_BLOCK);
            let mut left = *returns;
            while left != 0 {
                let n = left.trailing_zeros() as usize;
                left &= left - 1;
                if let Some((_, tap)) = &self.backs[n] {
                    self.detours[n].take(tap, feed, pairs, MAX_BLOCK, frames);
                }
            }
            let mut left = *members;
            while left != 0 {
                let n = left.trailing_zeros() as usize;
                left &= left - 1;
                let Some((input, _, tap)) = &self.sources[n] else { continue };
                let (strip, level) = (&controls.inputs[*input], &controls.sources[n]);
                let mixed = &mut self.inputs[*input];
                if live & 1 << input == 0 {
                    live |= 1 << input;
                    mixed[..strip.width.pairs()].iter_mut().for_each(|p| p[..frames].fill([0.0; 2]));
                }
                let target = level.target();
                tap.each(|from, to, sides, gain| {
                    if from < pairs && used & 1 << from != 0 {
                        let peaks = peaks(&feed[from * MAX_BLOCK..][..frames]).map(|p| p * target * gain);
                        level.add_peaks(
                            to,
                            sides.map_or(peaks, |(a, b)| if b == 0 { [peaks[a], 0.0] } else { [0.0, peaks[a]] }),
                        );
                    }
                });
                add_source(feed, pairs, tap, mixed, (&mut self.source_gains[n], target, self.smoothing), frames);
            }
            let mut left = *leavers;
            while left != 0 {
                let n = left.trailing_zeros() as usize;
                left &= left - 1;
                if let Some((input, _, tap, gain)) = &mut self.leaving[n] {
                    let mixed = &mut self.inputs[*input];
                    if live & 1 << *input == 0 {
                        live |= 1 << *input;
                        mixed[..controls.inputs[*input].width.pairs()]
                            .iter_mut()
                            .for_each(|p| p[..frames].fill([0.0; 2]));
                    }
                    add_source(feed, pairs, tap, mixed, (gain, 0.0, self.smoothing), frames);
                    if *gain != 0.0 {
                        continue;
                    }
                }
                self.leaving[n] = None;
                *leavers &= !(1 << n);
            }
        }
        live
    }

    /// `master` is an output, where its sound goes, and how many pairs that has.
    fn block(&mut self, frames: usize, now_ns: u64, mut master: Option<(usize, &mut [Frame], usize)>) {
        self.note_widths();
        let live = self.take_feeds(frames, now_ns);
        let controls = &*self.controls;
        let open = controls.open_buses();
        for b in bits(open) {
            let pairs = controls.buses[b].width.pairs();
            self.mix[b][..pairs].iter_mut().for_each(|p| p[..frames].fill([0.0; 2]));
        }
        let solo = bits(live).any(|i| controls.inputs[i].solo.load(Relaxed));
        let gain = |strip: &crate::Strip| match solo && !strip.solo.load(Relaxed) {
            true => 0.0,
            false => strip.level.target(),
        };
        let inputs = controls.inputs.iter().map(|i| &i.effects.ducking);
        let duckings = inputs.chain(controls.buses.iter().map(|b| &b.effects.ducking));
        let listened = duckings.clone().fold(0, |all, d| all | d.listens.load(Relaxed));

        for (i, strip) in controls.inputs.iter().enumerate() {
            if live & 1 << i == 0 {
                // jump: there is nothing to hear change
                self.strips[i].reset();
                self.effects[i].rest(&strip.effects);
                self.detours[i].rest(&strip.detour);
                match strip.loudness.is_on() {
                    true => self.weighing[i].silence(&strip.loudness, frames),
                    false => self.weighing[i].rest(),
                }
                continue;
            }
            let state = &mut self.strips[i];
            let input = &mut self.inputs[i][..state.pairs];
            if state.channels == 1 {
                one_of_both(&mut input[0][..frames]);
            }
            self.effects[i].run(&strip.effects, input, frames, |audio| {
                if controls.scope.watches(i, Spot::Equalizer) {
                    controls.scope.add(audio, 0..frames, 1.0);
                }
            });
            if let [pair] = input {
                let goes = self.outs[i].is_some();
                self.detours[i].run(&strip.detour, goes, self.rate, self.smoothing, &mut pair[..frames]);
                state.insert.run(self.rate, &mut pair[..frames]);
                if state.channels == 1 {
                    // what came back or a plugin made can have two sides
                    one_of_both(&mut pair[..frames]);
                }
            } else {
                self.detours[i].rest(&strip.detour);
            }
            if listened & 1 << i != 0 {
                listen(&mut self.heard[i], input, gain(strip) > 0.0, frames);
            }
        }
        for (ducked, ducking) in self.ducks.iter_mut().zip(duckings) {
            ducked.run(ducking, &self.heard, live, frames);
        }
        for i in bits(live) {
            let strip = &controls.inputs[i];
            let state = &mut self.strips[i];
            let input = &self.inputs[i][..state.pairs];
            let (gain, ducking) = (gain(strip), &strip.effects.ducking);
            let ducks = self.ducks[i].gains();
            // turned down only in some buses, it's still as loud itself
            let shown = ducks.filter(|_| ducking.everywhere.load(Relaxed));
            for (n, pair) in input.iter().enumerate() {
                match shown {
                    Some(ducks) => pair[..frames].chunks(RAMP).zip(ducks).for_each(|(step, duck)| {
                        strip.level.add_peaks(n, peaks(step).map(|p| p * gain * duck));
                    }),
                    None => strip.level.add_peaks(n, peaks(&pair[..frames]).map(|p| p * gain)),
                }
            }
            if controls.scope.watches(i, Spot::Level) {
                for (n, start) in (0..frames).step_by(RAMP).enumerate() {
                    let duck = shown.map_or(1.0, |d| d[n]);
                    controls.scope.add(input, start..(start + RAMP).min(frames), gain * duck);
                }
            }
            if strip.loudness.is_on() {
                for (n, start) in (0..frames).step_by(RAMP).enumerate() {
                    let duck = shown.map_or(1.0, |d| d[n]);
                    self.weighing[i].run(&strip.loudness, input, start..(start + RAMP).min(frames), gain * duck);
                }
            } else {
                self.weighing[i].rest();
            }
            for bus in bits((strip.routes.bits() | state.sounding) & open) {
                let widths = (state.channels, controls.buses[bus].width.channels());
                let to = &mut self.mix[bus][..widths.1.div_ceil(2)];
                let mut target = gain * strip.routes.target(bus);
                let mixed = &mut state.sends[bus];
                let converter = self.converters[way(i, Some(bus))].as_deref_mut();
                let now = (&mut state.mixes[bus], &*mixed, &self.gains);
                let (input, grid) = convert(
                    now,
                    converter,
                    (&strip.routes, bus, widths),
                    &mut target,
                    input,
                    &mut self.wide[..to.len()],
                    frames,
                );
                let mut send = |target, part| send(mixed, &grid, &self.gains, target, self.smoothing, input, to, part);
                let sounds = match ducks.filter(|_| ducking.acts_on(bus)) {
                    Some(ducks) => (0..frames)
                        .step_by(RAMP)
                        .zip(ducks)
                        .fold(false, |_, (start, duck)| send(target * duck, start..(start + RAMP).min(frames))),
                    None => send(target, 0..frames),
                };
                state.sounding = state.sounding & !(1 << bus) | (sounds as u64) << bus;
            }
        }

        // a bus is finished before it's sent on, so what feeds it comes first
        let mut feeds = [0u64; BUSES];
        for b in bits(open) {
            let to = (controls.buses[b].routes.bits() | self.strips[INPUTS + b].sounding) & open;
            bits(to).for_each(|to| feeds[to] |= 1 << b);
        }
        let mut left = open;
        while left != 0 {
            // While one send fades out and its opposite in, there is a loop for a moment. Then any bus will do.
            let next = bits(left).find(|b| feeds[*b] & left & !(1 << b) == 0);
            let b = next.unwrap_or(left.trailing_zeros() as usize);
            left &= !(1 << b);
            self.bus(b, open, left, frames);
        }
        // taking an empty one's place costs no memory
        let mut out = std::mem::take(&mut self.out);
        for i in 0..OUTPUTS {
            let leads = master.as_mut().filter(|m| m.0 == i).map(|m| (&mut *m.1, m.2));
            let Some(pairs) = self.outputs[i].as_ref().map(Output::pairs) else {
                if let Some((to, pairs)) = leads {
                    self.collect(i, to, pairs);
                }
                continue;
            };
            let out = &mut out[..frames * pairs];
            out.fill([0.0; 2]);
            // only once: some of it goes on from block to block
            let used = self.collect(i, out, pairs);
            if let Some((to, _)) = leads.filter(|(_, theirs)| *theirs == pairs) {
                to.copy_from_slice(out);
            }
            if let Some(output) = &mut self.outputs[i] {
                output.send(out, used, now_ns);
            }
        }
        self.out = out;
        for b in bits(self.was_open & !open) {
            // jump, should it be used again
            self.bus_gains[b] = 1.0;
            self.device_gains[b] = (1.0, 1.0);
            self.strips[INPUTS + b].reset();
            self.effects[INPUTS + b].reset();
            self.detours[INPUTS + b].rest(&self.controls.buses[b].detour);
            self.limiters[b] = Limiting::new(self.rate);
            self.lines[b].iter_mut().for_each(|l| l.restart());
            self.weighing[INPUTS + b].rest();
            self.ducks[INPUTS + b] = Ducked::new(self.rate);
            self.forget(b);
            self.mix[b].iter_mut().for_each(|p| p.fill([0.0; 2]));
        }
        self.was_open = open;
    }

    /// Nothing is in this bus any more.
    fn forget(&mut self, bus: usize) {
        for strip in self.strips.iter_mut().filter(|s| s.sounding & 1 << bus != 0) {
            strip.sounding &= !(1 << bus);
            strip.sends[bus] = Default::default();
        }
    }

    /// When a strip gets another number of channels, what's sent to and from it starts again.
    fn note_widths(&mut self) {
        let controls = self.controls.clone();
        let inputs = controls.inputs.iter().map(|i| i.width.channels());
        for (i, channels) in inputs.chain(controls.buses.iter().map(|b| b.width.channels())).enumerate() {
            if self.strips[i].channels != channels {
                self.strips[i].reset();
                (self.strips[i].channels, self.strips[i].pairs) = (channels, channels.div_ceil(2));
                if i >= INPUTS {
                    self.forget(i - INPUTS);
                }
            }
        }
    }

    /// Finishes a bus and sends it on, to those that are `left`.
    fn bus(&mut self, b: usize, open: u64, left: u64, frames: usize) {
        let bus = &self.controls.buses[b];
        let state = &mut self.strips[INPUTS + b];
        // taking an empty one's place costs no memory
        let mut whole = std::mem::take(&mut self.mix[b]);
        let mix = &mut whole[..state.pairs];
        if state.channels == 1 {
            // it was mixed into the first
            first_for_both(&mut mix[0][..frames]);
        }
        let scope = &self.controls.scope;
        self.effects[INPUTS + b].run(&bus.effects, mix, frames, |audio| {
            if scope.watches(INPUTS + b, Spot::Equalizer) {
                scope.add(audio, 0..frames, 1.0);
            }
        });
        let detour = &mut self.detours[INPUTS + b];
        if let [pair] = mix {
            let goes = self.outs[INPUTS + b].is_some();
            detour.run(&bus.detour, goes, self.rate, self.smoothing, &mut pair[..frames]);
            state.insert.run(self.rate, &mut pair[..frames]);
            if state.channels == 1 {
                one_of_both(&mut pair[..frames]);
            }
        } else {
            detour.rest(&bus.detour);
        }
        let (target, gain) = (bus.level.target(), &mut self.bus_gains[b]);
        let ducks = self.ducks[INPUTS + b].gains();
        if *gain != 1.0 || target != 1.0 || ducks.is_some() {
            for (n, start) in (0..frames).step_by(RAMP).enumerate() {
                let length = RAMP.min(frames - start);
                let (from, to) = step(gain, target * ducks.map_or(1.0, |d| d[n]), self.smoothing);
                let slope = (to - from) / length as f32;
                for pair in mix.iter_mut() {
                    for (i, frame) in pair[start..start + length].iter_mut().enumerate() {
                        let g = from + slope * (i + 1) as f32;
                        *frame = [frame[0] * g, frame[1] * g];
                    }
                }
            }
        }
        self.limiters[b].run(&bus.effects.limiter, mix, frames);
        let device = &mut self.device_gains[b];
        device.0 = device.1;
        for _ in (0..frames).step_by(RAMP) {
            step(&mut device.1, bus.level.device_gain(), self.smoothing);
        }
        let device = device.1;
        for (n, pair) in mix.iter().enumerate() {
            bus.level.add_peaks(n, peaks(&pair[..frames]).map(|p| p * device));
        }
        if scope.watches(INPUTS + b, Spot::Level) {
            scope.add(mix, 0..frames, device);
        }
        match bus.loudness.is_on() {
            true => self.weighing[INPUTS + b].run(&bus.loudness, mix, 0..frames, device),
            false => self.weighing[INPUTS + b].rest(),
        }
        for to in bits((bus.routes.bits() | state.sounding) & open) {
            let mut sounds = false;
            let mixed = &mut state.sends[to];
            if left & 1 << to != 0 {
                let widths = (state.channels, self.controls.buses[to].width.channels());
                let out = &mut self.mix[to][..widths.1.div_ceil(2)];
                let mut target = bus.routes.target(to) * device;
                let converter = self.converters[way(INPUTS + b, Some(to))].as_deref_mut();
                let now = (&mut state.mixes[to], &*mixed, &self.gains);
                let way = (&bus.routes, to, widths);
                let (mix, grid) = convert(now, converter, way, &mut target, mix, &mut self.wide[..out.len()], frames);
                sounds = send(mixed, &grid, &self.gains, target, self.smoothing, mix, out, 0..frames);
            } else {
                *mixed = Default::default();
            }
            state.sounding = state.sounding & !(1 << to) | (sounds as u64) << to;
        }
        if let Some(line) = &mut self.lines[b] {
            line.run(&bus.lag, &mut whole[..state.pairs], frames);
            if state.channels == 1 {
                first_for_both(&mut whole[0][..frames]);
            }
        }
        self.mix[b] = whole;
    }

    /// Adds everything that goes to an output to `out`. Returns the pairs that are in use, a bit each.
    fn collect(&mut self, output: usize, out: &mut [Frame], pairs: usize) -> u32 {
        let mut used = 0;
        for (i, tap) in self.taps.iter().enumerate() {
            let Some((_, tap)) = tap.as_ref().filter(|t| t.0 == output) else { continue };
            let b = i % BUSES;
            let mut mix = &self.mix[b][..];
            if i < BUSES {
                let how = (tap, &self.gains, self.smoothing);
                mix = &mix[..self.controls.buses[b].width.pairs()];
                let outputs = &self.controls.buses[b].outputs;
                let converter = self.converters[way(INPUTS + b, None)].as_deref_mut();
                let wide = &mut self.wide[..];
                match self.folded[b].run(outputs, how, converter, mix, wide, out, pairs) {
                    Fold::Usual => {}
                    Fold::Fading => mix = &self.wide[..mix.len()],
                    Fold::Done(ours) => {
                        used |= ours;
                        // when it's that one's turn, nothing is heard yet
                        self.crossed[b].restart();
                        continue;
                    }
                }
                if let Some(ours) = self.crossed[b].run(outputs, how, mix, out, pairs) {
                    used |= ours;
                    continue;
                }
            }
            used |= tap.used;
            // only its own device turns it down
            let (first, last) = if i < BUSES { (1.0, 1.0) } else { self.device_gains[b] };
            let slope = (last - first) / (out.len() / pairs) as f32;
            tap.each(|from, to, sides, gain| {
                if to < pairs {
                    let gain = |i: usize| gain * (first + slope * (i + 1) as f32);
                    add_part(&mix[from], out[to..].iter_mut().step_by(pairs), sides, gain);
                }
            });
        }
        for (out_to, detour) in self.outs.iter().zip(&self.detours).filter(|(_, d)| d.sends) {
            let Some((_, tap)) = out_to.as_ref().filter(|o| o.0 == output) else { continue };
            used |= tap.used;
            tap.each(|_, to, sides, gain| {
                if to < pairs {
                    add_part(detour.sent(), out[to..].iter_mut().step_by(pairs), sides, |_| gain);
                }
            });
        }
        used
    }
}

/// What a strip sends to a bus: its own channels, or others made of them. From one to the other it's silent for a moment.
/// `now` is what it does now, and how much of that is heard.
fn convert<'a>(
    (now, mixed, gains): (&mut Mix, &Mixed, &Gains),
    converter: Option<&mut Converter>,
    (routes, bus, (from, to)): (&crate::Routes, usize, (usize, usize)),
    target: &mut f32,
    input: &'a [Box<[Frame]>],
    wide: &'a mut [Box<[Frame]>],
    frames: usize,
) -> (&'a [Box<[Frame]>], Grid) {
    let wanted = Some(routes.mix(bus)).filter(|m| converter.is_some() && m.fits(from, to)).unwrap_or_default();
    if *now == Mix::Plain && wanted == Mix::Plain {
        return (input, grid(routes, bus, from, to));
    }
    let silent = mixed.iter().flatten().all(|gain| *gain == 0.0);
    if silent {
        *now = wanted;
    }
    if *now != wanted {
        *target = 0.0;
    }
    let Some(converter) = converter.filter(|_| *now != Mix::Plain) else {
        // it's gone only when nobody wanted it for a while
        *now = Mix::Plain;
        return (input, grid(routes, bus, from, to));
    };
    let own = routes.grid(bus);
    let levels = match *now {
        Mix::Adaptive => Grid::usual(to, to),
        now => own.unwrap_or_else(|| now.grid(from, to)),
    };
    if silent && *target == 0.0 {
        return (wide, levels);
    }
    if silent {
        // a single one is on both sides
        converter.start(*now, from.max(2), to);
    }
    let mut parts: Parts = [[0.0; CHANNELS]; CHANNELS];
    if *now == Mix::Adaptive {
        let grid = grid(routes, bus, from, to);
        for (i, row) in parts.iter_mut().enumerate().take(from) {
            row.iter_mut().enumerate().take(to).for_each(|(j, gain)| *gain = gains.of(grid.byte(i, j)));
        }
    }
    converter.run(&parts, routes.centre(bus) as f32 / 100.0, input, wide, frames);
    (wide, levels)
}

fn grid(routes: &crate::Routes, bus: usize, from: usize, to: usize) -> Grid {
    const USUAL: [[Grid; CHANNELS]; CHANNELS] = {
        let mut all = [[Grid::usual(2, 2); CHANNELS]; CHANNELS];
        let mut i = 0;
        while i < CHANNELS * CHANNELS {
            all[i / CHANNELS][i % CHANNELS] = Grid::usual(i / CHANNELS + 1, i % CHANNELS + 1);
            i += 1;
        }
        all
    };
    routes.grid(bus).unwrap_or(USUAL[from - 1][to - 1])
}

/// Makes one channel of two: what's in the middle stays as loud. Both sides have it.
fn one_of_both(pair: &mut [Frame]) {
    pair.iter_mut().for_each(|f| *f = [(f[0] + f[1]) / 2.0; 2]);
}
fn first_for_both(pair: &mut [Frame]) {
    pair.iter_mut().for_each(|f| f[1] = f[0]);
}

/// Mixes what a source has of its feed into its input, on the way from its gain now to the one it should have.
fn add_source(
    feed: &[Frame],
    pairs: usize,
    tap: &Tap,
    mixed: &mut Wide,
    (now, target, smoothing): (&mut f32, f32, f32),
    frames: usize,
) {
    if *now == 0.0 && target == 0.0 {
        return;
    }
    for start in (0..frames).step_by(RAMP) {
        let length = RAMP.min(frames - start);
        let (first, last) = step(now, target, smoothing);
        let slope = (last - first) / length as f32;
        tap.each(|from, to, sides, gain| {
            if from < pairs {
                let from = &feed[from * MAX_BLOCK + start..][..length];
                let to = mixed[to][start..start + length].iter_mut();
                add_part(from, to, sides, |i| (first + slope * (i + 1) as f32) * gain);
            }
        });
    }
}

/// Moves a gain one step towards its target; returns the old and new values.
pub(crate) fn step(gain: &mut f32, target: f32, smoothing: f32) -> (f32, f32) {
    let from = *gain;
    *gain += (target - from) * smoothing;
    if (*gain - target).abs() < 1e-5 {
        *gain = target;
    }
    (from, *gain)
}

/// Adds a part of a block of a strip to a bus, moving the gains towards their targets without a click. Returns whether any of it is still
/// heard.
#[allow(clippy::too_many_arguments)]
fn send(
    mixed: &mut Mixed,
    grid: &Grid,
    gains: &Gains,
    target: f32,
    smoothing: f32,
    from: &[Box<[Frame]>],
    to: &mut [Box<[Frame]>],
    part: Range<usize>,
) -> bool {
    let mut sounds = false;
    for (p, from) in from.iter().enumerate() {
        for (q, to) in to.iter_mut().enumerate() {
            let place = |a: usize, b: usize| (2 * p + a, 2 * q + b);
            let sides = [[place(0, 0), place(0, 1)], [place(1, 0), place(1, 1)]];
            let targets = sides.map(|s| s.map(|(i, j)| target * gains.of(grid.byte(i, j))));
            let mut now = sides.map(|s| s.map(|(i, j)| mixed[i][j]));
            if now == [[0.0; 2]; 2] && targets == [[0.0; 2]; 2] {
                continue;
            }
            let straight = |g: [[f32; 2]; 2]| g[0][1] == 0.0 && g[1][0] == 0.0 && g[0][0] == g[1][1];
            if straight(now) && straight(targets) {
                add(&mut now[0][0], targets[0][0], smoothing, &from[part.clone()], &mut to[part.clone()]);
                now[1][1] = now[0][0];
            } else {
                add_crossed(&mut now, targets, smoothing, &from[part.clone()], &mut to[part.clone()]);
            }
            sounds |= now != [[0.0; 2]; 2];
            for (s, now) in sides.iter().zip(now) {
                s.iter().zip(now).for_each(|((i, j), now)| mixed[*i][*j] = now);
            }
        }
    }
    sounds
}

/// Adds `input` to `output`, moving the gain towards its target without a click.
fn add(gain: &mut f32, target: f32, smoothing: f32, input: &[Frame], output: &mut [Frame]) {
    for (input, output) in input.chunks(RAMP).zip(output.chunks_mut(RAMP)) {
        let (from, to) = step(gain, target, smoothing);
        let slope = (to - from) / input.len() as f32;
        for (i, (x, y)) in input.iter().zip(output).enumerate() {
            let g = from + slope * (i + 1) as f32;
            y[0] += x[0] * g;
            y[1] += x[1] * g;
        }
    }
}

/// The same with a gain from each side to each side.
fn add_crossed(
    gains: &mut [[f32; 2]; 2],
    targets: [[f32; 2]; 2],
    smoothing: f32,
    input: &[Frame],
    output: &mut [Frame],
) {
    for (input, output) in input.chunks(RAMP).zip(output.chunks_mut(RAMP)) {
        let mut slope = [[0.0; 2]; 2];
        let first = *gains;
        for (a, b) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            let (from, to) = step(&mut gains[a][b], targets[a][b], smoothing);
            slope[a][b] = (to - from) / input.len() as f32;
        }
        for (i, (x, y)) in input.iter().zip(output).enumerate() {
            let n = (i + 1) as f32;
            let g = |a: usize, b: usize| first[a][b] + slope[a][b] * n;
            y[0] += x[0] * g(0, 0) + x[1] * g(1, 0);
            y[1] += x[0] * g(0, 1) + x[1] * g(1, 1);
        }
    }
}

use crate::effects::Chain;
use crate::insert::{Insert, Inserted};
use crate::{BUSES, Controls, Frame, INPUTS, Receiver, SOURCES, Sender};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// The largest block any device asks for at once. Links must see each block whole, or their timing is off.
pub const MAX_BLOCK: usize = 4096;
/// Gains move in steps this long, with a straight line in between.
const RAMP: usize = 32;
const RAMP_SECONDS: f32 = 0.005;

enum Change {
    /// With the input it's part of
    Source(usize, Option<(usize, Receiver)>),
    Bus(usize, Option<Sender>),
    /// Inputs, then buses
    Insert(usize, Option<Box<dyn Insert>>),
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
    /// Sets where a source's audio comes from, and the input it's mixed into.
    pub fn source(&mut self, index: usize, to: Option<(usize, Receiver)>) -> Result<(), PatchError> {
        let valid = index < SOURCES && to.as_ref().is_none_or(|(input, _)| *input < INPUTS);
        self.send(valid, Change::Source(index, to))
    }
    /// Sets where a bus goes, besides the master output.
    pub fn bus(&mut self, index: usize, sink: Option<Sender>) -> Result<(), PatchError> {
        self.send(index < BUSES, Change::Bus(index, sink))
    }
    /// Sets what an input's sound goes through, after its effects.
    pub fn input_insert(&mut self, index: usize, insert: Option<Box<dyn Insert>>) -> Result<(), PatchError> {
        self.send(index < INPUTS, Change::Insert(index, insert))
    }
    /// Sets what a bus's sound goes through, before its fader.
    pub fn bus_insert(&mut self, index: usize, insert: Option<Box<dyn Insert>>) -> Result<(), PatchError> {
        self.send(index < BUSES, Change::Insert(INPUTS + index, insert))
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

pub struct Engine {
    controls: Arc<Controls>,
    changes: rtrb::Consumer<Change>,
    returned: rtrb::Producer<Change>,
    sources: Box<[Option<(usize, Receiver)>]>,
    /// The sources of each input, a bit each
    members: [u128; INPUTS],
    source_gains: [f32; SOURCES],
    effects: Box<[Chain]>,
    sinks: Box<[Option<Sender>]>,
    /// Inputs, then buses
    inserts: Box<[Inserted]>,
    rate: u32,
    /// How much of each input is in each bus now, on its way to what the controls say
    sends: Box<[[f32; BUSES]]>,
    bus_sends: Box<[[f32; BUSES]]>,
    /// The buses each bus is still in, though it may be on its way out
    sounding: [u64; BUSES],
    bus_gains: [f32; BUSES],
    was_open: u64,
    smoothing: f32,
    source: Box<[Frame]>,
    input: Box<[Frame]>,
    mix: Box<[Box<[Frame]>]>,
}

pub fn engine(rate: u32, controls: Arc<Controls>) -> (Engine, Patch) {
    const CHANGES: usize = 2 * (SOURCES + INPUTS + 2 * BUSES);
    let (change, changes) = rtrb::RingBuffer::new(CHANGES);
    // room for everything that can be on its way back
    let (returned, collect) = rtrb::RingBuffer::new(2 * CHANGES);
    let block = || -> Box<[Frame]> { vec![[0.0; 2]; MAX_BLOCK].into() };
    let engine = Engine {
        controls,
        changes,
        returned,
        sources: (0..SOURCES).map(|_| None).collect(),
        members: [0; INPUTS],
        source_gains: [0.0; SOURCES],
        effects: (0..INPUTS).map(|_| Chain::new(rate)).collect(),
        sinks: (0..BUSES).map(|_| None).collect(),
        inserts: (0..INPUTS + BUSES).map(|_| Inserted::default()).collect(),
        rate,
        sends: vec![[0.0; BUSES]; INPUTS].into(),
        bus_sends: vec![[0.0; BUSES]; BUSES].into(),
        sounding: [0; BUSES],
        bus_gains: [1.0; BUSES],
        was_open: 0,
        smoothing: 1.0 - (-(RAMP as f32) / (RAMP_SECONDS * rate as f32)).exp(),
        source: block(),
        input: block(),
        mix: (0..BUSES).map(|_| block()).collect(),
    };
    (engine, Patch { changes: change, returned: collect })
}

/// The numbers of the bits that are set.
fn bits(mut set: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let bit = (set != 0).then(|| set.trailing_zeros() as usize)?;
        set &= set - 1;
        Some(bit)
    })
}

fn peaks(frames: &[Frame]) -> [f32; 2] {
    frames.iter().fold([0.0; 2], |p, f| [p[0].max(f[0].abs()), p[1].max(f[1].abs())])
}

impl Engine {
    /// Mixes the next frames, needed at `now_ns`. `out` gets the bus `master`, or silence without one.
    pub fn render(&mut self, master: Option<usize>, out: &mut [Frame], now_ns: u64) {
        self.take_changes();
        for block in out.chunks_mut(MAX_BLOCK) {
            self.block(block.len(), now_ns);
            match master.and_then(|m| self.mix.get(m)) {
                Some(mix) => block.copy_from_slice(&mix[..block.len()]),
                None => block.fill([0.0; 2]),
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
                Change::Source(i, new) => {
                    let input = new.as_ref().map(|(input, _)| *input);
                    let old = std::mem::replace(&mut self.sources[i], new);
                    if let Some((input, _)) = &old {
                        self.members[*input] &= !(1 << i);
                    }
                    if let Some(input) = input {
                        self.members[input] |= 1 << i;
                        // jump: it wasn't heard before
                        self.source_gains[i] = self.controls.sources[i].target();
                    }
                    Change::Source(i, old)
                }
                Change::Bus(i, new) => Change::Bus(i, std::mem::replace(&mut self.sinks[i], new)),
                Change::Insert(i, new) => Change::Insert(i, self.inserts[i].replace(new)),
            };
            let _ = self.returned.push(old);
        }
    }

    fn block(&mut self, frames: usize, now_ns: u64) {
        let controls = &*self.controls;
        let open = controls.open_buses();
        self.mix.iter_mut().for_each(|bus| bus[..frames].fill([0.0; 2]));
        let solo = controls.inputs.iter().zip(&self.members).any(|(s, m)| *m != 0 && s.solo.load(Relaxed));

        for (i, strip) in controls.inputs.iter().enumerate() {
            if self.members[i] == 0 {
                // jump: there is nothing to hear change
                self.sends[i] = [0.0; BUSES];
                self.effects[i].reset();
                self.inserts[i].reset();
                continue;
            }
            let input = &mut self.input[..frames];
            input.fill([0.0; 2]);
            let mut members = self.members[i];
            while members != 0 {
                let n = members.trailing_zeros() as usize;
                members &= members - 1;
                let Some((_, receiver)) = &mut self.sources[n] else { continue };
                let source = &mut self.source[..frames];
                receiver.pull(source, now_ns);
                for frame in source.iter_mut() {
                    // one bad sample from a device must not poison every bus
                    *frame = frame.map(|s| if s.is_finite() { s } else { 0.0 });
                }
                let level = &controls.sources[n];
                let target = level.target();
                level.add_peaks(peaks(source).map(|p| p * target));
                add(&mut self.source_gains[n], target, self.smoothing, source, input);
            }
            strip.effects.add_peak(peaks(input));
            self.effects[i].run(&strip.effects, input);
            self.inserts[i].run(self.rate, input);
            let gain = if solo && !strip.solo.load(Relaxed) { 0.0 } else { strip.level.target() };
            strip.level.add_peaks(peaks(input).map(|p| p * gain));
            for bus in bits(open) {
                let target = if strip.routed(bus) { gain } else { 0.0 };
                add(&mut self.sends[i][bus], target, self.smoothing, input, &mut self.mix[bus][..frames]);
            }
        }

        // a bus is finished before it's sent on, so what feeds it comes first
        let mut feeds = [0u64; BUSES];
        for b in bits(open) {
            let to = (controls.buses[b].routes.bits() | self.sounding[b]) & open;
            bits(to).for_each(|to| feeds[to] |= 1 << b);
        }
        let mut left = open;
        while left != 0 {
            // While one send fades out and its opposite in, there is a loop for a moment. Then any bus will do.
            let next = bits(left).find(|b| feeds[*b] & left & !(1 << b) == 0);
            let b = next.unwrap_or(left.trailing_zeros() as usize);
            left &= !(1 << b);
            self.bus(b, open, left, frames, now_ns);
        }
        for b in bits(self.was_open & !open) {
            // jump, should it be used again
            self.bus_gains[b] = 1.0;
            self.bus_sends[b] = [0.0; BUSES];
            self.sounding[b] = 0;
            self.inserts[INPUTS + b].reset();
            self.bus_sends.iter_mut().chain(self.sends.iter_mut()).for_each(|s| s[b] = 0.0);
        }
        self.was_open = open;
    }

    /// Finishes a bus and sends it on, to those that are `left`.
    fn bus(&mut self, b: usize, open: u64, left: u64, frames: usize, now_ns: u64) {
        let bus = &self.controls.buses[b];
        // taking an empty one's place costs no memory
        let mut whole = std::mem::take(&mut self.mix[b]);
        let mix = &mut whole[..frames];
        self.inserts[INPUTS + b].run(self.rate, mix);
        let target = bus.level.target();
        let gain = &mut self.bus_gains[b];
        for block in mix.chunks_mut(RAMP) {
            let (from, to) = step(gain, target, self.smoothing);
            let slope = (to - from) / block.len() as f32;
            for (i, frame) in block.iter_mut().enumerate() {
                let g = from + slope * (i + 1) as f32;
                *frame = [frame[0] * g, frame[1] * g];
            }
        }
        bus.level.add_peaks(peaks(mix));
        if let Some(sink) = &mut self.sinks[b] {
            sink.push(mix.iter().copied(), now_ns);
        }
        for to in bits((bus.routes.bits() | self.sounding[b]) & open) {
            let send = &mut self.bus_sends[b][to];
            if left & 1 << to != 0 {
                let target = if bus.routed(to) { 1.0 } else { 0.0 };
                add(send, target, self.smoothing, mix, &mut self.mix[to][..frames]);
            } else {
                *send = 0.0;
            }
            let bit = 1 << to;
            self.sounding[b] = self.sounding[b] & !bit | if *send != 0.0 { bit } else { 0 };
        }
        self.mix[b] = whole;
    }
}

/// Moves a gain one step towards its target; returns the old and new values.
fn step(gain: &mut f32, target: f32, smoothing: f32) -> (f32, f32) {
    let from = *gain;
    *gain += (target - from) * smoothing;
    if (*gain - target).abs() < 1e-5 {
        *gain = target;
    }
    (from, *gain)
}

/// Adds `input` to `output`, moving the gain towards its target without a click.
fn add(gain: &mut f32, target: f32, smoothing: f32, input: &[Frame], output: &mut [Frame]) {
    if *gain == 0.0 && target == 0.0 {
        return;
    }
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

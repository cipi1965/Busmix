use crate::{BUSES, Controls, Frame, INPUTS, Receiver, Sender};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// The largest block any device asks for at once. Links must see each block whole, or their timing is off.
pub const MAX_BLOCK: usize = 4096;
/// Gains move in steps this long, with a straight line in between.
const RAMP: usize = 32;
const RAMP_SECONDS: f32 = 0.005;

enum Change {
    Input(usize, Option<Receiver>),
    Bus(usize, Option<Sender>),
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
    /// Sets where an input's audio comes from.
    pub fn input(&mut self, index: usize, source: Option<Receiver>) -> Result<(), PatchError> {
        self.send(index < INPUTS, Change::Input(index, source))
    }
    /// Sets where a bus goes, besides the master output.
    pub fn bus(&mut self, index: usize, sink: Option<Sender>) -> Result<(), PatchError> {
        self.send(index < BUSES, Change::Bus(index, sink))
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
    sources: [Option<Receiver>; INPUTS],
    sinks: [Option<Sender>; BUSES],
    /// How much of each input is in each bus now, on its way to what the controls say
    sends: [[f32; BUSES]; INPUTS],
    bus_gains: [f32; BUSES],
    smoothing: f32,
    input: Box<[[Frame; MAX_BLOCK]; INPUTS]>,
    mix: Box<[[Frame; MAX_BLOCK]; BUSES]>,
}

pub fn engine(rate: u32, controls: Arc<Controls>) -> (Engine, Patch) {
    let (change, changes) = rtrb::RingBuffer::new(64);
    // room for everything that can be on its way back
    let (returned, collect) = rtrb::RingBuffer::new(64 + 64);
    let engine = Engine {
        controls,
        changes,
        returned,
        sources: Default::default(),
        sinks: Default::default(),
        sends: Default::default(),
        bus_gains: [1.0; BUSES],
        smoothing: 1.0 - (-(RAMP as f32) / (RAMP_SECONDS * rate as f32)).exp(),
        input: vec![[[0.0; 2]; MAX_BLOCK]; INPUTS].try_into().unwrap(),
        mix: vec![[[0.0; 2]; MAX_BLOCK]; BUSES].try_into().unwrap(),
    };
    (
        engine,
        Patch {
            changes: change,
            returned: collect,
        },
    )
}

fn peaks(frames: &[Frame]) -> [f32; 2] {
    frames.iter().fold([0.0; 2], |p, f| {
        [p[0].max(f[0].abs()), p[1].max(f[1].abs())]
    })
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
                Change::Input(i, new) => {
                    Change::Input(i, std::mem::replace(&mut self.sources[i], new))
                }
                Change::Bus(i, new) => Change::Bus(i, std::mem::replace(&mut self.sinks[i], new)),
            };
            let _ = self.returned.push(old);
        }
    }

    fn block(&mut self, frames: usize, now_ns: u64) {
        let controls = &*self.controls;
        self.mix
            .iter_mut()
            .for_each(|bus| bus[..frames].fill([0.0; 2]));
        let solo = controls.inputs.iter().any(|s| s.solo.load(Relaxed));

        for (i, strip) in controls.inputs.iter().enumerate() {
            let input = &mut self.input[i][..frames];
            match &mut self.sources[i] {
                Some(source) => source.pull(input, now_ns),
                None => {
                    // jump: there is nothing to hear change
                    self.sends[i] = [0.0; BUSES];
                    continue;
                }
            }
            for frame in input.iter_mut() {
                // one bad sample from a device must not poison every bus
                *frame = frame.map(|s| if s.is_finite() { s } else { 0.0 });
            }
            let gain = if solo && !strip.solo.load(Relaxed) {
                0.0
            } else {
                strip.level.target()
            };
            strip.level.add_peaks(peaks(input).map(|p| p * gain));
            for (bus, mix) in self.mix.iter_mut().enumerate() {
                let target = if strip.routed(bus) { gain } else { 0.0 };
                let send = &mut self.sends[i][bus];
                if *send == 0.0 && target == 0.0 {
                    continue;
                }
                ramp(
                    send,
                    target,
                    self.smoothing,
                    input,
                    &mut mix[..frames],
                    |mix, x, g| {
                        mix[0] += x[0] * g;
                        mix[1] += x[1] * g;
                    },
                );
            }
        }

        for (b, bus) in controls.buses.iter().enumerate() {
            let mix = &mut self.mix[b][..frames];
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
        }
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

fn ramp(
    gain: &mut f32,
    target: f32,
    smoothing: f32,
    input: &[Frame],
    output: &mut [Frame],
    apply: impl Fn(&mut Frame, &Frame, f32),
) {
    for (input, output) in input.chunks(RAMP).zip(output.chunks_mut(RAMP)) {
        let (from, to) = step(gain, target, smoothing);
        let slope = (to - from) / input.len() as f32;
        for (i, (x, y)) in input.iter().zip(output).enumerate() {
            apply(y, x, from + slope * (i + 1) as f32);
        }
    }
}

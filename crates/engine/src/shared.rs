//! Ends that have no clock of their own and follow the engine's, so that nothing between needs a link.

use crate::{Frame, Receiver, Sender};

/// Gives sound to the engine whenever it runs. Runs on the audio thread.
pub trait Supply: Send {
    fn pairs(&self) -> usize;
    /// Fills in the block's frames of a pair. Asked at most once for each pair, before the block's [`Drain::send`].
    fn fill(&mut self, pair: usize, out: &mut [Frame]);
}

/// Takes sound from the engine whenever it runs. Runs on the audio thread.
pub trait Drain: Send {
    fn pairs(&self) -> usize;
    /// Gets each block when it's finished. The pairs of each frame come one after the other. Those that aren't in
    /// `used`, a bit each, are silent.
    fn send(&mut self, frames: &[Frame], used: u32);
}

pub(crate) enum Feed {
    Link(Receiver),
    Shared(Box<dyn Supply>, u32),
}

impl Feed {
    pub fn pairs(&self) -> usize {
        match self {
            Feed::Link(receiver) => receiver.pairs(),
            Feed::Shared(supply, _) => supply.pairs(),
        }
    }
    /// The pairs that are wanted, a bit each
    pub fn used(&mut self) -> &mut u32 {
        match self {
            Feed::Link(receiver) => &mut receiver.used,
            Feed::Shared(_, used) => used,
        }
    }
    /// Fills in the frames of each pair that's used, `apart` from each other.
    pub fn run(&mut self, frames: usize, now_ns: u64, out: &mut [Frame], apart: usize) {
        // one bad sample from a device must not poison every bus
        let clean = |frame: Frame| frame.map(|s| if s.is_finite() { s } else { 0.0 });
        match self {
            Feed::Link(receiver) => {
                receiver.run(frames, now_ns, |i, pair, frame| out[pair * apart + i] = clean(frame));
            }
            Feed::Shared(supply, used) => {
                for pair in (0..supply.pairs()).filter(|p| *used & 1 << p != 0) {
                    let out = &mut out[pair * apart..][..frames];
                    supply.fill(pair, out);
                    out.iter_mut().for_each(|f| *f = clean(*f));
                }
            }
        }
    }
}

pub(crate) enum Output {
    Link(Sender),
    Shared(Box<dyn Drain>),
}

impl Output {
    pub fn pairs(&self) -> usize {
        match self {
            Output::Link(sender) => sender.pairs(),
            Output::Shared(drain) => drain.pairs(),
        }
    }
    pub fn send(&mut self, frames: &[Frame], used: u32, now_ns: u64) {
        match self {
            Output::Link(sender) => {
                sender.set_used(used);
                sender.push(frames.iter().copied(), now_ns);
            }
            Output::Shared(drain) => drain.send(frames, used),
        }
    }
}

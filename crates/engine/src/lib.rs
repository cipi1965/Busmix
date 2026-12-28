//! The mixer: stereo inputs, each a mix of any number of sources, and buses. Inputs and buses go to any bus.
//!
//! One device, the master, calls [`Engine::render`] from its audio callback. Every other device has its own clock
//! and is joined to the engine by a [`link`], which resamples continuously so that neither side runs dry.
//!
//! Nothing called from an audio thread locks, allocates, frees or makes a system call.

mod controls;
mod effects;
mod engine;
mod insert;
mod link;
mod master;
mod resample;

pub use controls::{Bus, Controls, Level, Routes, Strip};
pub use effects::{Compressor, Effects, Equalizer, Gate, Param};
pub use engine::{Disconnected, Engine, MAX_BLOCK, Patch, PatchError, engine};
pub use insert::{Insert, Seam};
pub use link::{LinkStats, Receiver, Sender, State, link, link_with};
pub use master::Master;
pub use resample::Quality;

/// The most there can be of each. Unused ones cost next to nothing.
pub const INPUTS: usize = 64;
pub const BUSES: usize = 64;
pub const SOURCES: usize = 128;

/// A stereo sample pair.
pub type Frame = [f32; 2];

/// Nanoseconds on a monotonic clock shared by every device.
pub fn now_ns() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
}

//! The mixer: inputs, each a mix of any number of sources, and buses. Inputs and buses go to any bus, through a grid that
//! says which channels go where. A strip has 1 to 4 pairs of channels.
//!
//! One device, the master, calls [`Engine::render`] from its audio callback. Every other device has its own clock
//! and is joined to the engine by a [`link`], which resamples continuously so that neither side runs dry.
//!
//! Nothing called from an audio thread locks, allocates, frees or makes a system call. The one exception is the first
//! [`Engine::render`] on a thread, which makes the tables that noise removal needs there.

mod controls;
mod convert;
mod denoise;
mod detour;
mod duck;
mod effects;
mod engine;
mod grid;
mod handover;
mod insert;
mod lag;
mod link;
mod loudness;
mod master;
mod matrix;
mod resample;
mod scope;
mod shared;
mod tap;

pub use controls::{Bus, Controls, Level, Routes, Strip};
pub use convert::{Converter, Downmix, Mix};
pub use detour::{Delay, Detour};
pub use effects::{Compressor, Ducking, Effects, Equalizer, Gate, Limiter, NoiseRemoval, Param, STEEPEST_SHELF};
pub use engine::{Disconnected, Engine, MAX_BLOCK, Patch, PatchError, engine};
pub use grid::{Cell, Grid};
pub use handover::{Baton, Conductor, NOBODY, Player};
pub use insert::{Insert, Seam};
pub use lag::{Lag, Line};
pub use link::{LinkStats, Receiver, Sender, State, direct, link, link_wide, link_with};
pub use loudness::{Loudness, Measured, Steps};
pub use master::Master;
pub use matrix::{Matrix, Outputs};
pub use resample::{Quality, Resampler};
pub use scope::{Scope, Spot};
pub use shared::{Drain, Supply};
pub use tap::Tap;

/// The most there can be of each. Unused ones cost next to nothing.
pub const INPUTS: usize = 64;
pub const BUSES: usize = 64;
pub const SOURCES: usize = 128;
/// Inputs and buses
pub const STRIPS: usize = INPUTS + BUSES;
/// Devices, applications and others that sources take their sound from, or that a strip's sound comes back from
pub const FEEDS: usize = SOURCES + STRIPS + 1;
/// Devices and others that buses go to, or that a strip's sound goes out to
pub const OUTPUTS: usize = 4 * BUSES + STRIPS + 1;

/// The most pairs of channels a strip can have, and a device.
pub const PAIRS: usize = 4;
pub const CHANNELS: usize = 2 * PAIRS;
pub const DEVICE_PAIRS: usize = 32;

/// A pair of samples: of a strip's channels 1 and 2, or 3 and 4, and so on.
pub type Frame = [f32; 2];

/// Nanoseconds on a monotonic clock shared by every device.
pub fn now_ns() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
}

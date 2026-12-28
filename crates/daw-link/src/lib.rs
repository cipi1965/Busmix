//! What the mixer and its driver in music programs share.
//!
//! The mixer is the [server](Server): whenever its engine has mixed a block, it leaves what goes to the programs in
//! shared memory, moves the clock on, and wakes them. Each program is a [client](Client): it works in periods of its own
//! size on what's there, and leaves its sound a fixed time ahead of the clock, where the engine finds it. Nobody waits
//! for anybody: what isn't there in time is silent.
//!
//! The memory outlives the mixer while a program uses it, so a mixer that's started again goes on in the same place.

mod client;
mod memory;
mod server;

pub use client::{Client, Period, Table};
pub use memory::Memory;
pub use server::{Name, Server};

pub type Result<T> = std::result::Result<T, String>;

/// The most channels there can be each way.
pub const CHANNELS: usize = 64;
/// The most programs at once.
pub const CLIENTS: usize = 8;
/// The sizes a program's period can have.
pub const PERIODS: std::ops::RangeInclusive<usize> = 32..=2048;

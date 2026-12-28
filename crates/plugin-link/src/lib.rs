//! What the mixer and the program that runs its plugins share.
//!
//! Each strip with plugins has a [lane](Lane): the mixer writes its sound there and takes what comes back one block
//! later. The mixer never waits. What isn't ready in time, because a plugin is slow or the program is gone, is
//! replaced by the sound as it was before the plugins.

mod base64;
mod lane;
mod memory;
mod message;

pub use lane::{Lane, LaneStats, Work, Worker};
pub use memory::{LANES, Map, Memory, Signal};
pub use message::{FromHelper, Kind, Plugin, ToHelper, receive, send};

/// Binary data as text, for the configuration file.
pub mod text {
    pub use crate::base64::{decode, encode};
}

pub type Result<T> = std::result::Result<T, String>;

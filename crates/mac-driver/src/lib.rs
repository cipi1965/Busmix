//! Virtual audio devices for macOS.
//!
//! A cable is two devices that share a clock and a buffer: one that applications see, and a hidden one with the
//! opposite direction that the mixer opens by its UID. Both have the
//! channels and the rate the mixer sets, usually 2 and 48 kHz.
//!
//! | cable | applications see | the mixer opens |
//! |---|---|---|
//! | `mic` | a microphone | a hidden output |
//! | `out` | an output | a hidden microphone |
//! | `own` | nothing: it's hidden | a hidden output |
//! | `app` | a microphone that's another one for each application | a hidden output, for those that were given none |
//!
//! The mixer sets which cables there are, through a property of the plug-in ([`LIST`]). They stay when it ends, and
//! after a restart, so that applications don't lose the device they were set to.
#![cfg(target_os = "macos")]
// Apple's constants keep their names
#![allow(non_upper_case_globals)]

pub mod abi;
pub mod host;
mod objects;
mod ring;

pub use objects::{LIST, MAX, RATE};

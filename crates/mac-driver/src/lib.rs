//! Virtual audio devices for macOS.
//!
//! A cable is two devices that share a clock and a buffer: one that applications see, and a hidden one with the
//! opposite direction that the mixer opens by its UID. Both run at 48 kHz stereo.
//!
//! | cables | applications see | the mixer opens |
//! |---|---|---|
//! | `b1` to `b3` | a microphone | a hidden output |
//! | `in1` to `in3` | an output | a hidden microphone |
#![cfg(target_os = "macos")]
// Apple's constants keep their names
#![allow(non_upper_case_globals)]

pub mod abi;
mod objects;
mod ring;

pub use objects::{CABLES, RATE};

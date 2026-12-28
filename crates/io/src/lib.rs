//! Connects the engine to audio devices, applications and virtual devices, and keeps it connected.

mod clock;
mod config;
mod effects;
pub mod files;
mod old;
mod session;
mod stream;

#[cfg(target_os = "macos")]
#[path = "mac.rs"]
pub mod platform;
#[cfg(windows)]
#[path = "windows/mod.rs"]
pub mod platform;

pub use busmix_engine as engine;
pub use config::{Bus, Config, From, Input, Source, new_id};
pub use effects::{Compressor, Equalizer, Gate};
pub use session::{BusPlace, Goes, InputPlace, Layout, Session, SlotStatus, SourcePlace, Status};
pub use stream::{Activity, InputFn, OutputFn, Stream};

pub type Result<T> = std::result::Result<T, String>;

/// The rate the engine mixes at, whatever the devices use.
pub const RATE: u32 = 48_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    /// Stays the same when the device is reconnected
    pub id: String,
    pub name: String,
    /// Channels
    pub inputs: u32,
    pub outputs: u32,
    pub rate: u32,
    pub default_input: bool,
    pub default_output: bool,
    /// One of the mixer's virtual devices
    pub own: bool,
    /// Part of the computer. Windows doesn't say, so it's never set there.
    pub built_in: bool,
}

/// An application that can be recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    /// Bundle identifier on macOS, program name on Windows
    pub id: String,
    pub name: String,
    pub playing: bool,
    /// Something a person would call an application, not a part of the system
    pub regular: bool,
}

/// A virtual device, as applications see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cable {
    /// Stays the same under another name
    pub id: String,
    pub name: String,
    /// Applications record from it, rather than play to it
    pub microphone: bool,
}

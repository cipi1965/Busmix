//! Connects the engine to audio devices, applications and virtual devices, and keeps it connected.

mod catalog;
mod clock;
mod config;
mod control;
mod effects;
pub mod files;
mod history;
mod loudness;
mod midi;
mod old;
mod output;
mod plugins;
#[cfg(all(feature = "probe", target_os = "macos"))]
pub mod probe;
mod recorder;
mod scenes;
pub mod sendspin;
mod session;
mod stream;
mod vban;
mod volume;

#[cfg(target_os = "macos")]
#[path = "mac.rs"]
pub mod platform;
#[cfg(windows)]
#[path = "windows/mod.rs"]
pub mod platform;

pub use busmix_engine as engine;
pub use busmix_plugin_link::{Kind, Plugin as FoundPlugin};
pub use busmix_recorder::{Format, Kind as FileKind};
pub use busmix_sendspin::{Paired, Status as Sendspin};
pub use busmix_vban::{address as vban_address, stream_name};
pub use catalog::{Found, Unusable};
pub use config::{
    Bus, Config, Conversion, Crossing, Delay, Detour, Faders, From, Input, Plugin, Sound, Source, Way, crossings,
    new_id,
};
pub use control::{Control, Does, MidiSettings, fader_decibels, fader_position};
pub use effects::{Compressor, Ducking, Equalizer, Gate, Limiter, NoiseRemoval, Preset};
pub use loudness::Measure;
pub use midi::{Midi, MidiDevice, Signal};
pub use plugins::{Condition, PluginPlace, PluginStatus, Strip};
pub use recorder::{Recorded, Recorder, RecorderStatus, recorded, room};
pub use scenes::{Kept, Scene};
pub use session::{BusPlace, DetourPlace, Goes, InputPlace, Layout, Session, SlotStatus, SourcePlace, Status};
pub use stream::{Activity, InputFn, OutputFn, Shape, Stream};
pub use vban::{Place, Sent, Stream as VbanStream, Vban, VbanSource};
pub use volume::Volume;

pub type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    /// Stays the same when the device is reconnected
    pub id: String,
    pub name: String,
    /// Channels
    pub inputs: u32,
    pub outputs: u32,
    /// Those for the left and right side, counted from 0
    pub stereo_inputs: [usize; 2],
    pub stereo_outputs: [usize; 2],
    pub rate: u32,
    pub default_input: bool,
    pub default_output: bool,
    /// One of the mixer's virtual devices
    pub own: bool,
    /// Part of the computer. Windows doesn't say, so it's never set there.
    pub built_in: bool,
    /// Why it can't be used now, for an ASIO device. What it has isn't known then.
    pub problem: Option<String>,
}

/// What the ID of an ASIO device begins with. Its inputs and outputs have one clock and one ID.
const ASIO: &str = "asio:";

impl Device {
    pub fn is_asio(&self) -> bool {
        self.id.starts_with(ASIO)
    }
    /// It's just being tried, so more is known soon.
    pub fn is_tried(&self) -> bool {
        self.problem.as_deref() == Some(TRYING)
    }
}

const TRYING: &str = "being tried";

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

/// An application that plays to the virtual output of its input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Routed {
    pub app: String,
    /// The virtual output's ID
    pub cable: String,
    /// Whose level is the application's
    pub source: usize,
}

/// An application that records one of our virtual microphones instead of the default one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hears {
    pub app: String,
    /// The virtual microphone's ID
    pub cable: String,
}

/// An application that records now
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listener {
    pub app: String,
    /// Which of our virtual microphones, by their IDs
    pub hears: Vec<String>,
    /// Another microphone, perhaps besides
    pub others: bool,
}

/// A virtual device, as applications see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cable {
    /// Stays the same under another name
    pub id: String,
    pub name: String,
    /// Applications record from it, rather than play to it
    pub microphone: bool,
    /// 2, 4, 6 or 8
    pub channels: usize,
    /// Only chosen applications use it. Others don't see it, where that's possible.
    pub hidden: bool,
    /// The system shows a volume for it, and leaves that to us
    pub volume: bool,
}

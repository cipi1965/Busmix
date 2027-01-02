use crate::control::{Control, MidiSettings};
use crate::scenes::Scene;
use crate::{Compressor, Ducking, Equalizer, Gate, Limiter, NoiseRemoval, Recorder, Result, Shape, old, vban};
use busmix_engine::{BUSES, CHANNELS, Cell, Grid, INPUTS, Lag, Level, Matrix, Mix, Routes, SOURCES};
use busmix_plugin_link::Kind;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::Ordering::Relaxed;

/// Where audio comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum From {
    /// A device's ID or name, or `default`
    Device(String),
    /// An application's ID
    App(String),
    /// The input is a virtual output with its name: what applications play to that
    Output,
    /// What music programs play to the channels with the input's name, on the mixer's own ASIO device (Windows)
    Daw,
    /// What a Sendspin server like Music Assistant plays to a speaker with the input's name
    Sendspin,
    /// A stream that another computer sends with VBAN
    Vban(vban::Stream),
    /// A test tone of this frequency
    Tone(f32),
}

impl From {
    /// What an input can be only once, and what that is
    pub(crate) const ONCE: [(From, &str); 3] =
        [(From::Output, "a virtual output"), (From::Daw, "an output in DAWs"), (From::Sendspin, "a Sendspin speaker")];
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub from: From,
    /// Which of its channels are used, counted from 1: one is for both sides. Without any, the usual ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<usize>,
    /// For an application: keep playing it directly too
    #[serde(default, skip_serializing_if = "is_default")]
    pub direct: bool,
    /// For a VBAN stream: how long after it was sent it's played, in milliseconds. What comes later is lost.
    #[serde(default = "usual_delay", skip_serializing_if = "is_usual_delay")]
    pub delay: u32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub gain: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub mute: bool,
}

impl Source {
    pub fn new(from: From) -> Self {
        Self { from, channels: vec![], direct: false, delay: vban::DELAY, gain: 0.0, mute: false }
    }
}

/// A strip's insert: its sound goes out after its effects, and what comes back goes on to its plugins.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Detour {
    /// Otherwise the strip plays its own sound, though that still goes out
    #[serde(skip_serializing_if = "is_on")]
    pub on: bool,
    /// It goes through a music program, which sees two devices or channels with the strip's name, not through a device
    #[serde(skip_serializing_if = "is_default")]
    pub daw: bool,
    /// The device it goes out to: an ID or name, or `default`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Which of its channels, counted from 1. Without any, the usual ones.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<usize>,
    /// The same for the way back
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<usize>,
    /// How loud it goes out and comes back, in dB
    #[serde(skip_serializing_if = "is_default")]
    pub send: f32,
    #[serde(rename = "return", skip_serializing_if = "is_default")]
    pub back: f32,
    /// Silence while nothing can come back, not the strip's own sound
    #[serde(skip_serializing_if = "is_default")]
    pub silent: bool,
}

impl Detour {
    pub(crate) fn apply(&self, to: &busmix_engine::Detour) {
        to.reset();
        to.on.store(self.on, Relaxed);
        to.silent.store(self.silent, Relaxed);
        to.send.set_db(self.send);
        to.back.set_db(self.back);
        to.set_returns(self.daw || self.input.is_some());
    }
}

impl Default for Detour {
    fn default() -> Self {
        Self {
            on: true,
            daw: false,
            output: None,
            outputs: vec![],
            input: None,
            inputs: vec![],
            send: 0.0,
            back: 0.0,
            silent: false,
        }
    }
}

/// Added to a strip's ID for the devices that music programs see
pub(crate) const SEND: &str = "-send";
pub(crate) const RETURN: &str = "-return";

/// The most a strip can have
pub(crate) const PLUGINS: usize = 32;

fn usual_delay() -> u32 {
    vban::DELAY
}
fn is_usual_delay(delay: &u32) -> bool {
    *delay == vban::DELAY
}
fn yes() -> bool {
    true
}
fn is_on(on: &bool) -> bool {
    *on
}
fn two() -> usize {
    2
}
fn is_two(channels: &usize) -> bool {
    *channels == 2
}

/// A channel of a strip, one of the bus it goes to, both counted from 1, and how loud it is there, in dB up to 0.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Crossing(pub usize, pub usize, pub f32);

/// The crossings that are on
pub fn crossings(grid: &Grid) -> Vec<Crossing> {
    let all = (0..CHANNELS).flat_map(|from| (0..CHANNELS).map(move |to| (from, to)));
    let on = all.map(|(from, to)| (from, to, grid.cell(from, to))).filter(|c| c.2.on);
    on.map(|(from, to, cell)| Crossing(from + 1, to + 1, cell.db)).collect()
}
pub(crate) fn grid(crossings: &[Crossing]) -> Grid {
    let mut grid = Grid::default();
    crossings.iter().for_each(|Crossing(from, to, db)| grid.set(from - 1, to - 1, Cell { on: true, db: *db }));
    grid
}

/// How a strip's channels become those of a bus.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conversion {
    pub to: Way,
    /// For surround, how much of the middle the centre gets, in percent
    #[serde(default = "usual_centre", skip_serializing_if = "is_usual_centre")]
    pub centre: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Way {
    /// Fewer channels, where nothing cancels itself
    Adaptive,
    /// The same from every speaker
    Everywhere,
    /// The middle in the centre, and the room behind
    Surround,
}

fn usual_centre() -> u8 {
    Routes::CENTRE
}
fn is_usual_centre(centre: &u8) -> bool {
    *centre == Routes::CENTRE
}

impl Conversion {
    /// None if they're only added up
    pub fn of(routes: &Routes, bus: usize) -> Option<Self> {
        let to = match routes.mix(bus) {
            Mix::Plain => return None,
            Mix::Adaptive => Way::Adaptive,
            Mix::Everywhere => Way::Everywhere,
            Mix::Surround => Way::Surround,
        };
        Some(Self { to, centre: routes.centre(bus) })
    }
    pub(crate) fn mix(self) -> Mix {
        match self.to {
            Way::Adaptive => Mix::Adaptive,
            Way::Everywhere => Mix::Everywhere,
            Way::Surround => Mix::Surround,
        }
    }
}

/// The same for the device of a bus
pub(crate) fn matrix(crossings: &[Crossing]) -> Matrix {
    let mut matrix = Matrix::default();
    crossings.iter().for_each(|Crossing(from, to, db)| matrix.set(from - 1, to - 1, Cell { on: true, db: *db }));
    matrix
}
pub(crate) fn matrix_crossings(matrix: &Matrix) -> Vec<Crossing> {
    matrix.on().map(|(from, to, cell)| Crossing(from + 1, to + 1, cell.db)).collect()
}
pub(crate) fn check_matrix(bus: &Bus) -> Result<()> {
    let fits = |Crossing(from, to, db): &Crossing| {
        (1..=bus.channels).contains(from) && (1..=Shape::MOST).contains(to) && (Level::MIN_DB..=0.0).contains(db)
    };
    match &bus.matrix {
        Some(_) if bus.device.is_none() => Err(format!("{} has a matrix, but no device", bus.name)),
        Some(all) if !all.iter().all(fits) => {
            Err(format!("{} and its device don't have all channels of its matrix", bus.name))
        }
        _ => Ok(()),
    }
}

pub(crate) fn check_channels(channels: usize) -> Result<()> {
    let fits = channels == 1 || (2..=CHANNELS).step_by(2).any(|c| c == channels);
    if fits { Ok(()) } else { Err(format!("a strip can have 1, 2, 4, 6 or 8 channels, not {channels}")) }
}
/// How many channels a strip has for devices and others outside: a mono one is the same on both sides there, and mixes
/// both into one.
pub(crate) fn outside(channels: usize) -> usize {
    channels.max(2)
}
/// Of a device
pub(crate) fn check_chosen(channels: &[usize], strip: usize) -> Result<()> {
    let known = channels.iter().all(|c| (1..=Shape::MOST).contains(c));
    let once = (1..channels.len()).all(|i| !channels[..i].contains(&channels[i]));
    if known && once && channels.len() <= outside(strip) {
        Ok(())
    } else {
        Err(format!("{channels:?} can't be the channels of a device for a strip with {strip}"))
    }
}

/// A plugin that a strip's sound goes through.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plugin {
    pub kind: Kind,
    /// Its maker's ID for it, the same on every computer
    pub id: String,
    /// To show it where it isn't installed
    pub name: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub maker: String,
    #[serde(default = "yes")]
    pub on: bool,
    /// Its settings, which only it understands
    #[serde(default, skip_serializing_if = "is_default")]
    pub state: String,
}

impl Plugin {
    /// One with its usual settings
    pub fn new(plugin: &busmix_plugin_link::Plugin) -> Self {
        let (id, name, maker) = (plugin.id.clone(), plugin.name.clone(), plugin.maker.clone());
        Self { kind: plugin.kind, id, name, maker, on: true, state: String::new() }
    }
    pub(crate) fn check(&self) -> Result<()> {
        let text = |t: &str| t.len() <= 256 && !t.chars().any(char::is_control);
        if self.id.is_empty() || ![&self.id, &self.name, &self.maker].into_iter().all(|t| text(t)) {
            return Err(format!("{:?} can't be a plugin's ID or name", self.id));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// Never changes. A virtual output is known to applications by it.
    pub id: String,
    /// What controllers know it by: input1, input2. It keeps it until it's removed. 0 if it has none yet.
    #[serde(default, skip_serializing_if = "is_default")]
    pub number: u32,
    pub name: String,
    /// How many it has: 2, 4, 6 or 8
    #[serde(default = "two", skip_serializing_if = "is_two")]
    pub channels: usize,
    #[serde(default, skip_serializing_if = "is_default")]
    pub gain: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub mute: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub solo: bool,
    /// The IDs of the buses it goes to
    #[serde(default)]
    pub to: Vec<String>,
    /// How loud it is in them, in dB up to 0, by their IDs. Also remembered for others.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub levels: BTreeMap<String, f32>,
    /// Which of its channels go to which of theirs, where that's not as usual, by their IDs. Others are off.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub grids: BTreeMap<String, Vec<Crossing>>,
    /// How they become more or fewer channels, if they aren't only added up. Then the grid of more channels has the
    /// level of each, from its number to the same.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mixes: BTreeMap<String, Conversion>,
    /// Its effects, in the order the sound goes through them
    #[serde(default, skip_serializing_if = "is_default")]
    pub noise: NoiseRemoval,
    #[serde(default, skip_serializing_if = "is_default")]
    pub gate: Gate,
    #[serde(default, skip_serializing_if = "is_default")]
    pub equalizer: Equalizer,
    #[serde(default, skip_serializing_if = "is_default")]
    pub compressor: Compressor,
    #[serde(default, skip_serializing_if = "is_default")]
    pub ducking: Ducking,
    #[serde(default, rename = "insert", skip_serializing_if = "is_default")]
    pub detour: Detour,
    #[serde(default, rename = "plugin", skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<Plugin>,
    /// How loud it should be, in LUFS, for its loudness tab
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness_target: Option<f32>,
    /// All mixed together
    #[serde(default, rename = "source", skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<Source>,
}

impl Input {
    /// Whether applications see it as an output
    fn is_output(&self) -> bool {
        self.sources.iter().any(|s| s.from == From::Output)
    }
    /// One without sources that goes nowhere yet
    pub fn new(id: String, name: String) -> Self {
        Self {
            id,
            number: 0,
            name,
            channels: 2,
            gain: 0.0,
            mute: false,
            solo: false,
            to: vec![],
            levels: BTreeMap::new(),
            grids: BTreeMap::new(),
            mixes: BTreeMap::new(),
            noise: NoiseRemoval::default(),
            gate: Gate::default(),
            equalizer: Equalizer::default(),
            compressor: Compressor::default(),
            ducking: Ducking::default(),
            detour: Detour::default(),
            plugins: vec![],
            loudness_target: None,
            sources: vec![],
        }
    }
}

/// A bus is physical if it has a device, and virtual otherwise.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bus {
    /// Never changes. A virtual microphone is known to applications by it.
    pub id: String,
    /// What controllers know it by: physical1, virtual1. Each kind has its own.
    #[serde(default, skip_serializing_if = "is_default")]
    pub number: u32,
    pub name: String,
    /// How many it has: 2, 4, 6 or 8
    #[serde(default = "two", skip_serializing_if = "is_two")]
    pub channels: usize,
    /// What it plays to: a device's ID or name, or `default`
    #[serde(default, skip_serializing_if = "is_default")]
    pub device: Option<String>,
    /// Which of the device's channels, counted from 1: one gets both sides. Without any, the usual ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<usize>,
    /// Instead of that, which of its channels go to which of the device's. Others are off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matrix: Option<Vec<Crossing>>,
    /// Whether nothing cancels itself when a device gets fewer channels
    #[serde(default, skip_serializing_if = "is_default")]
    pub adaptive: bool,
    /// Whether applications see a virtual bus as a microphone with its name
    #[serde(default, skip_serializing_if = "is_default")]
    pub microphone: bool,
    /// Whether music programs can record a virtual bus from the mixer's own ASIO device (Windows)
    #[serde(default, skip_serializing_if = "is_default")]
    pub daw: bool,
    /// The applications that record a virtual bus instead of a microphone: program names on Windows, bundle identifiers on
    /// a Mac. Each is only in one bus.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub heard_by: Vec<String>,
    /// A virtual bus that's recorded into files
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorder: Option<Recorder>,
    /// Whether Sendspin servers like Music Assistant can play it on their speakers
    #[serde(default, skip_serializing_if = "is_default")]
    pub sendspin: bool,
    /// Where it's sent with VBAN
    #[serde(default, skip_serializing_if = "is_default")]
    pub vban: vban::Sent,
    /// Whether the fader of a physical bus is the volume of its device too
    #[serde(default, skip_serializing_if = "is_default")]
    pub device_volume: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub gain: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub mute: bool,
    /// The IDs of the buses it goes to
    #[serde(default, skip_serializing_if = "is_default")]
    pub to: Vec<String>,
    /// How loud it is in them, in dB up to 0, by their IDs. Also remembered for others.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub levels: BTreeMap<String, f32>,
    /// Which of its channels go to which of theirs, where that's not as usual, by their IDs. Others are off.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub grids: BTreeMap<String, Vec<Crossing>>,
    /// How they become more or fewer channels, if they aren't only added up. Then the grid of more channels has the
    /// level of each, from its number to the same.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mixes: BTreeMap<String, Conversion>,
    /// Its effects, in the order the sound goes through them. The limiter comes last, after the plugins and the fader.
    #[serde(default, skip_serializing_if = "is_default")]
    pub noise: NoiseRemoval,
    #[serde(default, skip_serializing_if = "is_default")]
    pub equalizer: Equalizer,
    #[serde(default, skip_serializing_if = "is_default")]
    pub compressor: Compressor,
    #[serde(default, skip_serializing_if = "is_default")]
    pub ducking: Ducking,
    #[serde(default, skip_serializing_if = "is_default")]
    pub limiter: Limiter,
    #[serde(default, rename = "insert", skip_serializing_if = "is_default")]
    pub detour: Detour,
    /// What its sound goes through, before the fader
    #[serde(default, rename = "plugin", skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<Plugin>,
    /// The last thing on the way to its device, to applications and to the network
    #[serde(default, skip_serializing_if = "is_default")]
    pub delay: Delay,
    /// How loud it should be, in LUFS, for its loudness tab
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness_target: Option<f32>,
}

/// How much later a bus plays, in milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Delay {
    pub on: bool,
    /// All of it
    pub all: f32,
    /// More for each of its channels, in their order. The others have none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<f32>,
}

impl Delay {
    pub(crate) fn check(&self, channels: usize) -> Result<()> {
        if !(0.0..=Lag::MOST).contains(&self.all) {
            return Err(format!("a delay can be 0 to {} ms, not {}", Lag::MOST, self.all));
        }
        if self.channels.len() > channels {
            return Err(format!("there are {} delays for {channels} channels", self.channels.len()));
        }
        match self.channels.iter().find(|ms| !(0.0..=Lag::MOST_MORE).contains(*ms)) {
            Some(ms) => Err(format!("a channel's delay can be 0 to {} ms, not {ms}", Lag::MOST_MORE)),
            None => Ok(()),
        }
    }
    pub(crate) fn of(lag: &Lag) -> Self {
        let round = |ms: f32| (ms * 10.0).round() / 10.0;
        let mut channels: Vec<_> = lag.channels.iter().map(|c| round(c.get())).collect();
        channels.truncate(channels.iter().rposition(|ms| *ms > 0.0).map_or(0, |last| last + 1));
        Self { on: lag.on.load(Relaxed), all: round(lag.all.get()), channels }
    }
    pub(crate) fn apply(&self, lag: &Lag) {
        lag.all.set(self.all);
        let channels = self.channels.iter().copied().chain(std::iter::repeat(0.0));
        lag.channels.iter().zip(channels).for_each(|(channel, ms)| channel.set(ms));
        lag.on.store(self.on, Relaxed);
    }
}

pub(crate) fn check_target(target: Option<f32>) -> Result<()> {
    match target {
        Some(lufs) if !(-60.0..0.0).contains(&lufs) => Err(format!("{lufs} LUFS can't be a target: use -60 to -1")),
        _ => Ok(()),
    }
}

impl Bus {
    /// A virtual one that goes nowhere yet
    pub fn new(id: String, name: String) -> Self {
        Self {
            id,
            number: 0,
            name,
            channels: 2,
            device: None,
            outputs: vec![],
            matrix: None,
            adaptive: false,
            microphone: false,
            daw: false,
            heard_by: vec![],
            recorder: None,
            sendspin: false,
            vban: vban::Sent::default(),
            device_volume: false,
            gain: 0.0,
            mute: false,
            to: vec![],
            levels: BTreeMap::new(),
            grids: BTreeMap::new(),
            mixes: BTreeMap::new(),
            noise: NoiseRemoval::default(),
            equalizer: Equalizer::default(),
            compressor: Compressor::default(),
            ducking: Ducking::default(),
            limiter: Limiter::default(),
            detour: Detour::default(),
            plugins: vec![],
            delay: Delay::default(),
            loudness_target: None,
        }
    }
}

/// How the mixer runs.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Sound {
    /// What the engine mixes at, and the rate of the virtual devices. Real ones keep their own.
    pub rate: u32,
    /// Frames of that rate in each block. Devices that can't have that many take the nearest they can.
    pub buffer: u32,
}

impl Default for Sound {
    fn default() -> Self {
        Self { rate: 48_000, buffer: 480 }
    }
}

impl Sound {
    pub const RATES: [u32; 3] = [44_100, 48_000, 96_000];
    pub const BUFFERS: [u32; 7] = [32, 64, 96, 128, 256, 480, 1024];

    pub fn check(self) -> Result<()> {
        if !Self::RATES.contains(&self.rate) {
            return Err(format!("the sample rate can be {:?}, not {}", Self::RATES, self.rate));
        }
        Self::check_buffer(self.buffer)
    }
    pub(crate) fn check_buffer(buffer: u32) -> Result<()> {
        let buffers = 32..=2048;
        if buffers.contains(&buffer) { Ok(()) } else { Err(format!("the buffer can have {buffers:?} samples")) }
    }
    /// The size of a block that's as long at another rate
    pub fn frames_at(self, rate: u32) -> u32 {
        (self.buffer as f64 * rate as f64 / self.rate as f64).round() as u32
    }
}

/// The faders of inputs and buses
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Faders {
    /// How far up they go, in dB
    pub most: f32,
}
impl Default for Faders {
    fn default() -> Self {
        Self { most: Level::MAX_DB }
    }
}

impl Faders {
    /// What the window has to choose from
    pub const MOST: [f32; 6] = [6.0, 12.0, 18.0, 24.0, 30.0, 36.0];

    pub fn check(self) -> Result<()> {
        let fits = 6.0..=36.0;
        if fits.contains(&self.most) {
            Ok(())
        } else {
            Err(format!("faders can go up to {fits:?} dB, not {}", self.most))
        }
    }
}

/// A mixer setup, as in the configuration file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "File", into = "File")]
pub struct Config {
    pub sound: Sound,
    /// The buffers of devices that have their own, by the devices' IDs
    pub buffers: BTreeMap<String, u32>,
    /// The ID of the bus whose device is the clock for all others while it's connected
    pub main: Option<String>,
    /// The ID of the microphone for all applications that don't record a bus, while some do (Mac). Without it, it's the
    /// default input.
    pub microphone: Option<String>,
    /// The ID of the input whose virtual output is kept as the system's default output
    pub output: Option<String>,
    /// The ID of the bus that the system's volume buttons control meanwhile. Without it, it's the main output.
    pub volume_buttons: Option<String>,
    pub inputs: Vec<Input>,
    /// Without that one, the first with a connected device is the clock
    pub buses: Vec<Bus>,
    /// Where VBAN streams come in
    pub vban_port: VbanPort,
    pub faders: Faders,
    pub scenes: Vec<Scene>,
    /// What keys and MIDI devices do
    pub controls: Vec<Control>,
    pub midi: MidiSettings,
}

/// The UDP port of VBAN
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VbanPort {
    pub port: u16,
}
impl Default for VbanPort {
    fn default() -> Self {
        Self { port: busmix_vban::PORT }
    }
}

/// How a [`Config`] is written.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default, skip_serializing_if = "is_default")]
    sound: FileSound,
    #[serde(default, skip_serializing_if = "is_default")]
    vban: VbanPort,
    #[serde(default, skip_serializing_if = "is_default")]
    faders: Faders,
    #[serde(default, rename = "input", skip_serializing_if = "Vec::is_empty")]
    inputs: Vec<Input>,
    #[serde(default, rename = "bus", skip_serializing_if = "Vec::is_empty")]
    buses: Vec<Bus>,
    #[serde(default, rename = "scene", skip_serializing_if = "Vec::is_empty")]
    scenes: Vec<Scene>,
    #[serde(default, rename = "control", skip_serializing_if = "Vec::is_empty")]
    controls: Vec<Control>,
    #[serde(default, skip_serializing_if = "is_default")]
    midi: MidiSettings,
}

#[derive(PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FileSound {
    rate: u32,
    buffer: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    main: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    microphone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    volume_buttons: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    devices: BTreeMap<String, u32>,
}
impl Default for FileSound {
    fn default() -> Self {
        let Sound { rate, buffer } = Sound::default();
        let devices = BTreeMap::new();
        Self { rate, buffer, main: None, microphone: None, output: None, volume_buttons: None, devices }
    }
}

impl std::convert::From<File> for Config {
    fn from(File { sound, vban, faders, inputs, buses, scenes, controls, midi }: File) -> Self {
        let FileSound { rate, buffer, main, microphone, output, volume_buttons, devices } = sound;
        let sound = Sound { rate, buffer };
        Self {
            sound,
            buffers: devices,
            main,
            microphone,
            output,
            volume_buttons,
            inputs,
            buses,
            vban_port: vban,
            faders,
            scenes,
            controls,
            midi,
        }
    }
}
impl std::convert::From<Config> for File {
    fn from(config: Config) -> Self {
        let Config { sound, buffers, main, microphone, output, volume_buttons, .. } = config;
        let Config { inputs, buses, vban_port, faders, scenes, controls, midi, .. } = config;
        let Sound { rate, buffer } = sound;
        let sound = FileSound { rate, buffer, main, microphone, output, volume_buttons, devices: buffers };
        Self { sound, vban: vban_port, faders, inputs, buses, scenes, controls, midi }
    }
}

/// An ID nothing had before: an application set to a removed device mustn't end up with another one.
pub fn new_id() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!("{:012x}", RandomState::new().hash_one(0) >> 16)
}

/// The lowest that isn't used
pub(crate) fn free_number(used: impl Iterator<Item = u32> + Clone) -> u32 {
    (1..).find(|n| used.clone().all(|u| u != *n)).unwrap_or_default()
}

/// It's what a bus is for, so there's nothing else like that.
pub(crate) fn check_recorder(bus: &Bus) -> Result<()> {
    let Some(recorder) = &bus.recorder else { return Ok(()) };
    if bus.device.is_some() || bus.microphone || bus.daw || !bus.heard_by.is_empty() {
        return Err(format!("{} can't be a recorder and something else", bus.name));
    }
    recorder.format().check(bus.channels).map_err(|e| format!("{}: {e}", bus.name))
}

pub(crate) fn check_name(name: &str) -> Result<()> {
    let fits = !name.trim().is_empty() && name.chars().count() <= 64 && !name.chars().any(char::is_control);
    if fits { Ok(()) } else { Err(format!("{name:?} can't be a name: use 1 to 64 characters")) }
}

impl Config {
    /// Also takes files from before buses had names.
    pub fn parse(text: &str) -> Result<Self> {
        let config = match old::parse(text)? {
            Some(config) => config,
            None => toml::from_str(text).map_err(|e| e.to_string())?,
        };
        config.check()?;
        Ok(config.numbered())
    }

    /// Forgets what's said about strips and scenes that aren't there.
    pub(crate) fn prune(&mut self) {
        let inputs: HashSet<String> = self.inputs.iter().map(|i| i.id.clone()).collect();
        let buses: HashSet<String> = self.buses.iter().map(|b| b.id.clone()).collect();
        let physical = |id: &String| self.buses.iter().any(|b| b.id == *id && b.device.is_some());
        self.main = self.main.take().filter(physical);
        self.output = self.output.take().filter(|id| self.inputs.iter().any(|i| i.id == *id && i.is_output()));
        self.volume_buttons = self.volume_buttons.take().filter(|id| buses.contains(id));
        macro_rules! ways {
            ($strip:ident) => {
                $strip.to.retain(|id| buses.contains(id));
                $strip.levels.retain(|id, _| buses.contains(id));
                $strip.grids.retain(|id, _| buses.contains(id));
                $strip.mixes.retain(|id, _| buses.contains(id));
                $strip.ducking.listens_to.retain(|id| inputs.contains(id));
                $strip.ducking.acts_on.iter_mut().for_each(|a| a.retain(|id| buses.contains(id)));
            };
        }
        for input in &mut self.inputs {
            ways!(input);
        }
        for bus in &mut self.buses {
            ways!(bus);
        }
        let scenes = &self.scenes;
        let there = |id: &str| inputs.contains(id) || buses.contains(id) || scenes.iter().any(|s| s.id == id);
        self.controls.retain(|c| c.does.ids().iter().all(|id| there(id)));
    }

    /// Gives a number to strips without one, and to those with one that's there already.
    pub(crate) fn numbered(mut self) -> Self {
        fn number<'a>(all: impl Iterator<Item = &'a mut u32>) {
            let (mut used, mut without) = (vec![], vec![]);
            for number in all {
                if *number > 0 && !used.contains(number) { used.push(*number) } else { without.push(number) }
            }
            for number in without {
                *number = free_number(used.iter().copied());
                used.push(*number);
            }
        }
        number(self.inputs.iter_mut().map(|i| &mut i.number));
        for physical in [true, false] {
            let buses = self.buses.iter_mut().filter(|b| b.device.is_some() == physical);
            number(buses.map(|b| &mut b.number));
        }
        self
    }

    pub fn check(&self) -> Result<()> {
        self.sound.check()?;
        vban::check_port(self.vban_port.port)?;
        self.faders.check()?;
        self.buffers.values().try_for_each(|b| Sound::check_buffer(*b))?;
        let sources: usize = self.inputs.iter().map(|i| i.sources.len()).sum();
        for (n, most, what) in
            [(self.inputs.len(), INPUTS, "inputs"), (self.buses.len(), BUSES, "buses"), (sources, SOURCES, "sources")]
        {
            if n > most {
                return Err(format!("{n} {what}: there can be {most}"));
            }
        }
        let mut ids = HashSet::new();
        let inputs = self.inputs.iter().map(|i| (&i.id, &i.name));
        for (id, name) in inputs.chain(self.buses.iter().map(|b| (&b.id, &b.name))) {
            check_name(name)?;
            let known = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
            if id.is_empty() || id.len() > 64 || !id.chars().all(known) {
                return Err(format!("{id:?} can't be an ID: use letters, digits, - and _"));
            }
            if !ids.insert(id) {
                return Err(format!("the ID {id} is there twice"));
            }
        }
        let mut scenes = HashSet::new();
        for scene in &self.scenes {
            scene.check()?;
            if scene.id.is_empty() || ids.contains(&scene.id) || !scenes.insert(&scene.id) {
                return Err(format!("the scene {} needs an ID of its own", scene.name));
            }
        }
        self.controls.iter().try_for_each(Control::check)?;
        if let Some(main) = &self.main
            && !self.buses.iter().any(|b| b.id == *main && b.device.is_some())
        {
            return Err(format!("the main output can't be {main}: there is no bus with that ID and a device"));
        }
        if let Some(output) = &self.output
            && !self.inputs.iter().any(|i| i.id == *output && i.is_output())
        {
            return Err(format!(
                "the system's output can't be {output}: there is no input with that ID that shows as one"
            ));
        }
        if let Some(bus) = &self.volume_buttons
            && !self.buses.iter().any(|b| b.id == *bus)
        {
            return Err(format!("the volume buttons can't control {bus}: there is no bus with that ID"));
        }
        for plugins in self.inputs.iter().map(|i| &i.plugins).chain(self.buses.iter().map(|b| &b.plugins)) {
            if plugins.len() > PLUGINS {
                return Err(format!("{} plugins: there can be {PLUGINS} on a strip", plugins.len()));
            }
            plugins.iter().try_for_each(Plugin::check)?;
        }
        for (id, detour) in self.detours() {
            check_chosen(&detour.outputs, 2).and_then(|()| check_chosen(&detour.inputs, 2))?;
            for end in [SEND, RETURN].map(|end| format!("{id}{end}")) {
                if detour.daw && (end.len() > 64 || ids.contains(&end)) {
                    return Err(format!("{id} needs another ID, so that its insert can have {end}"));
                }
            }
        }
        let widths = self.inputs.iter().map(|i| i.channels).chain(self.buses.iter().map(|b| b.channels));
        widths.into_iter().try_for_each(check_channels)?;
        self.buses.iter().try_for_each(|b| b.delay.check(b.channels).map_err(|e| format!("{}: {e}", b.name)))?;
        let targets = self.inputs.iter().map(|i| i.loudness_target);
        targets.chain(self.buses.iter().map(|b| b.loudness_target)).try_for_each(check_target)?;
        for input in &self.inputs {
            input.sources.iter().try_for_each(|s| check_chosen(&s.channels, input.channels))?;
        }
        self.buses.iter().try_for_each(|b| check_chosen(&b.outputs, b.channels).and_then(|()| check_matrix(b)))?;
        let places: HashMap<&str, usize> = self.buses.iter().enumerate().map(|(i, b)| (b.id.as_str(), i)).collect();
        let place = |id: &String| places.get(id.as_str()).copied().ok_or(format!("there is no bus with the ID {id}"));
        let strips = self.inputs.iter().map(|i| (&i.name, i.channels, &i.grids, &i.mixes));
        let strips = strips.chain(self.buses.iter().map(|b| (&b.name, b.channels, &b.grids, &b.mixes)));
        for (name, channels, grids, mixes) in strips {
            for (id, conversion) in mixes {
                let bus = &self.buses[place(id)?];
                if !conversion.mix().fits(channels, bus.channels) {
                    let widths = format!("{channels} channels can't become {}", bus.channels);
                    return Err(format!("{name} to {}: {widths} in that way", bus.name));
                }
                if conversion.centre > 100 {
                    return Err(format!("{name} to {}: centre is 0 to 100", bus.name));
                }
            }
            for (id, crossings) in grids {
                let bus = &self.buses[place(id)?];
                let levels = mixes.get(id).is_some_and(|m| m.mix().is_up());
                let fits = |Crossing(from, to, db): &Crossing| {
                    (if levels { from == to } else { (1..=channels).contains(from) })
                        && (1..=bus.channels).contains(to)
                        && (Level::MIN_DB..=0.0).contains(db)
                };
                if !crossings.iter().all(fits) {
                    return Err(format!("{name} and {} don't have all the channels it sends", bus.name));
                }
            }
        }
        for input in &self.inputs {
            input.to.iter().chain(input.levels.keys()).try_for_each(|id| place(id).map(drop))?;
            for (from, what) in From::ONCE {
                if input.sources.iter().filter(|s| s.from == from).count() > 1 {
                    return Err(format!("{} is {what} twice", input.name));
                }
            }
            for source in &input.sources {
                vban::check_delay(source.delay)?;
                match &source.from {
                    From::Tone(hz) if !(1.0..20_000.0).contains(hz) => return Err(format!("a tone of {hz} Hz")),
                    From::Vban(stream) => stream.check()?,
                    _ => {}
                }
            }
        }
        let mut to = vec![];
        for bus in &self.buses {
            if (bus.microphone || bus.daw) && bus.device.is_some() {
                return Err(format!("{} can't have a device and be a microphone", bus.name));
            }
            if !bus.heard_by.is_empty() && bus.device.is_some() {
                return Err(format!("{} can't have a device and be recorded by applications", bus.name));
            }
            for app in &bus.heard_by {
                let same = self.buses.iter().flat_map(|b| &b.heard_by).filter(|a| a.eq_ignore_ascii_case(app));
                if app.is_empty() || app.chars().any(char::is_control) || same.count() > 1 {
                    return Err(format!("{app:?} can't record {}, or is there twice", bus.name));
                }
            }
            check_recorder(bus)?;
            bus.vban.check()?;
            bus.levels.keys().try_for_each(|id| place(id).map(drop))?;
            to.push(bus.to.iter().map(place).collect::<Result<Vec<_>>>()?);
        }
        // take away buses that go nowhere (any more) until nothing changes: what's left goes round
        let mut left: HashSet<usize> = (0..to.len()).collect();
        while let Some(end) = left.iter().copied().find(|b| to[*b].iter().all(|t| !left.contains(t))) {
            left.remove(&end);
        }
        if let Some(b) = left.iter().min() {
            return Err(format!("{} comes back to itself through other buses", self.buses[*b].name));
        }
        let own = if cfg!(windows) { 0 } else { 2 * self.detours().filter(|(_, d)| d.daw).count() };
        if self.cables().count() + own > BUSES {
            return Err(format!("there can be {BUSES} virtual devices"));
        }
        Ok(())
    }

    fn detours(&self) -> impl Iterator<Item = (&String, &Detour)> {
        let inputs = self.inputs.iter().map(|i| (&i.id, &i.detour));
        inputs.chain(self.buses.iter().map(|b| (&b.id, &b.detour)))
    }

    /// The IDs of the devices applications see, but for those of inserts.
    fn cables(&self) -> impl Iterator<Item = &str> {
        let outputs = self.inputs.iter().filter(|i| i.sources.iter().any(|s| s.from == From::Output));
        let microphones = self.buses.iter().filter(|b| b.microphone || !b.heard_by.is_empty());
        outputs.map(|i| i.id.as_str()).chain(microphones.map(|b| b.id.as_str()))
    }
}

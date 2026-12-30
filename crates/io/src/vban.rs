//! VBAN streams as sources, and buses that are sent as such.

use crate::session::lock;
use crate::stream::{Activity, Backend, InputFn, OutputFn, Shape, Stream as Running};
use crate::{Result, clock, platform};
use busmix_engine::{Frame, SOURCES, now_ns};
use busmix_vban::{Arrived, Arriving, Destination, Format, Listener, Sample, Sender, StreamId, Timeline, check_name};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// How long after it was sent sound is played if nobody changed that, in milliseconds
pub(crate) const DELAY: u32 = 20;
const DELAYS: std::ops::RangeInclusive<u32> = 5..=200;
/// Said of a stream without packets
pub(crate) const NOTHING: &str = "nothing is arriving";
/// What the engine can take, from the slowest to the fastest
const RATES: std::ops::RangeInclusive<u32> = 8_000..=192_000;

pub(crate) fn check_port(port: u16) -> Result<()> {
    if port >= 1024 { Ok(()) } else { Err("The port can be 1024 to 65535".into()) }
}
pub(crate) fn check_delay(delay: u32) -> Result<()> {
    if DELAYS.contains(&delay) { Ok(()) } else { Err(format!("the delay can be {DELAYS:?} ms, not {delay}")) }
}

/// A stream that another computer sends
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stream {
    pub name: String,
    /// Who sends it: nobody else's is taken
    pub address: Ipv4Addr,
}

impl Stream {
    /// Others aren't as strict with names, so whatever can arrive is right.
    pub fn check(&self) -> Result<()> {
        let fits = !self.name.is_empty() && self.name.chars().count() <= 16 && !self.name.chars().any(char::is_control);
        if fits { Ok(()) } else { Err("The name of a stream has 1 to 16 letters, digits or signs".into()) }
    }
    fn id(&self) -> StreamId {
        StreamId { name: self.name.clone(), address: self.address }
    }
}

fn usual_port() -> u16 {
    busmix_vban::PORT
}
fn is_usual_port(port: &u16) -> bool {
    *port == busmix_vban::PORT
}
fn sixteen() -> u32 {
    16
}
fn is_off(on: &bool) -> bool {
    !*on
}

/// Where a bus is sent, and what the stream is called there
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub address: Ipv4Addr,
    #[serde(default = "usual_port", skip_serializing_if = "is_usual_port")]
    pub port: u16,
    pub name: String,
    /// 16 or 24
    #[serde(default = "sixteen")]
    pub bits: u32,
}

impl Place {
    pub const PORT: u16 = busmix_vban::PORT;

    pub fn check(&self) -> Result<()> {
        check_name(&self.name).and_then(|()| check_port(self.port))?;
        if self.address.is_unspecified() {
            return Err(format!("{} isn't the address of a computer", self.address));
        }
        if [16, 24].contains(&self.bits) {
            Ok(())
        } else {
            Err(format!("a stream has 16 or 24 bits, not {}", self.bits))
        }
    }
    fn destination(&self) -> Destination {
        let sample = if self.bits == 24 { Sample::I24 } else { Sample::I16 };
        Destination { to: SocketAddrV4::new(self.address, self.port), name: self.name.clone(), sample }
    }
}

/// Whether a bus is sent, and where. While it isn't, the places are kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sent {
    #[serde(default, skip_serializing_if = "is_off")]
    pub on: bool,
    #[serde(default, rename = "to", skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<Place>,
}

impl Sent {
    /// The most places a bus can be sent to
    pub const MOST: usize = 8;

    pub fn check(&self) -> Result<()> {
        if self.places.len() > Self::MOST {
            return Err(format!("a bus can be sent to {} places", Self::MOST));
        }
        self.places.iter().try_for_each(Place::check)
    }
    /// There's something to do
    pub fn sends(&self) -> bool {
        self.on && !self.places.is_empty()
    }
}

/// What's known about the network
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vban {
    /// Why nothing can arrive
    pub problem: Option<String>,
    /// The streams that others send here now, with their formats
    pub arriving: Vec<(Stream, String)>,
}

/// How a source does that's a stream
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VbanSource {
    /// If it's arriving
    pub format: Option<String>,
    /// Packets lost in the last minute
    pub lost: u64,
}

/// Such as "48 kHz, 16 bit, stereo"
fn format_name(rate: u32, bits: u32, channels: usize) -> String {
    let channels = match channels {
        1 => "mono".into(),
        2 => "stereo".into(),
        n => format!("{n} channels"),
    };
    format!("{} kHz, {bits} bit, {channels}", rate as f64 / 1000.0)
}
fn describe(format: Format) -> String {
    format_name(format.rate, format.sample.bits(), format.channels)
}

/// How many packets were lost, second by second
struct Lost(Mutex<[(u64, u64); 60]>);

impl Default for Lost {
    fn default() -> Self {
        Self(Mutex::new([(0, 0); 60]))
    }
}

impl Lost {
    fn add(&self, lost: u64, now: u64) {
        let second = now / 1_000_000_000;
        let mut all = lock(&self.0);
        let place = &mut all[second as usize % 60];
        *place = if place.0 == second { (second, place.1 + lost) } else { (second, lost) };
    }
    fn last_minute(&self, now: u64) -> u64 {
        let second = now / 1_000_000_000;
        lock(&self.0).iter().filter(|(at, _)| second.saturating_sub(*at) < 60).map(|(_, lost)| lost).sum()
    }
}

/// Everything that comes in and goes out
pub(crate) struct Network {
    /// Where it listens: only for this computer in tests
    address: Ipv4Addr,
    listener: Mutex<Option<Listener>>,
    problem: Mutex<Option<String>>,
    /// Someone looks at what's arriving
    pub watched: AtomicBool,
    /// By the sources' places
    delays: Vec<AtomicU32>,
    lost: Vec<Lost>,
    /// Where buses are sent, by their IDs
    places: Mutex<BTreeMap<String, Arc<Out>>>,
}

#[derive(Default)]
struct Out {
    places: Mutex<Vec<Destination>>,
    /// Goes up when they change
    version: AtomicU64,
    problem: Mutex<Option<String>>,
}

impl Network {
    /// A hidden one can only be reached from this computer.
    pub fn new(hidden: bool) -> Self {
        Self {
            address: if hidden { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED },
            listener: Mutex::default(),
            problem: Mutex::default(),
            watched: AtomicBool::new(false),
            delays: (0..SOURCES).map(|_| AtomicU32::new(DELAY)).collect(),
            lost: (0..SOURCES).map(|_| Lost::default()).collect(),
            places: Mutex::default(),
        }
    }

    /// Listens while that's of any use.
    pub fn listen(&self, port: Option<u16>) {
        let mut listener = lock(&self.listener);
        if listener.as_ref().map(|l| l.port) == port {
            return;
        }
        *listener = None;
        let Some(port) = port else {
            *lock(&self.problem) = None;
            return;
        };
        match Listener::start(self.address, port, || platform::audio_thread(5_000_000)) {
            Ok(started) => {
                *listener = Some(started);
                *lock(&self.problem) = None;
            }
            Err(e) => {
                let taken = e.kind() == std::io::ErrorKind::AddrInUse;
                let why = if taken { format!("port {port} is taken") } else { format!("port {port}: {e}") };
                *lock(&self.problem) = Some(why);
            }
        }
    }

    pub fn status(&self) -> Vban {
        let arriving = lock(&self.listener).as_ref().map_or(vec![], Listener::arriving);
        let one =
            |Arriving { stream, format }| (Stream { name: stream.name, address: stream.address }, describe(format));
        Vban { problem: lock(&self.problem).clone(), arriving: arriving.into_iter().map(one).collect() }
    }

    pub fn set_delay(&self, source: usize, delay: u32) {
        self.delays[source].store(delay, Relaxed);
    }
    pub fn source(&self, source: usize, stream: &Stream) -> VbanSource {
        let format = lock(&self.listener).as_ref().and_then(|l| l.format(&stream.id())).map(describe);
        VbanSource { format, lost: self.lost[source].last_minute(now_ns()) }
    }
    /// Why nothing is heard of a stream
    pub fn problem(&self, stream: &Stream) -> Option<String> {
        if let Some(problem) = lock(&self.problem).clone() {
            return Some(problem);
        }
        let arrives = lock(&self.listener).as_ref().is_some_and(|l| l.format(&stream.id()).is_some());
        (!arrives).then(|| NOTHING.into())
    }

    /// Sets where buses are sent, by their IDs.
    pub fn send<'a>(&self, buses: impl Iterator<Item = (&'a str, &'a Sent)>) {
        let mut all = lock(&self.places);
        let mut old = std::mem::take(&mut *all);
        for (id, sent) in buses {
            let out = old.remove(id).unwrap_or_default();
            let places: Vec<_> = sent.places.iter().map(Place::destination).collect();
            let mut now = lock(&out.places);
            if *now != places {
                *now = places;
                out.version.fetch_add(1, Relaxed);
            }
            drop(now);
            all.insert(id.into(), out);
        }
    }
    pub fn sending_problem(&self, bus: &str) -> Option<String> {
        let out = lock(&self.places).get(bus).cloned()?;
        lock(&out.problem).clone()
    }

    /// Plays a stream as a source, if it's arriving.
    pub fn open(
        self: &Arc<Self>,
        stream: &Stream,
        source: usize,
        make: impl FnOnce(Shape) -> InputFn,
    ) -> Result<Running> {
        let (format, packets) = {
            let listener = lock(&self.listener);
            let listener = listener.as_ref().ok_or_else(|| self.problem(stream).unwrap_or(NOTHING.into()))?;
            let format = listener.format(&stream.id()).ok_or(NOTHING)?;
            if !RATES.contains(&format.rate) {
                return Err(format!("its rate is {} kHz", format.rate as f64 / 1000.0));
            }
            (format, listener.packets(&stream.id()))
        };
        self.set_lost(source);
        let shape = Shape::new(format.rate, format.channels);
        let (network, send) = (self.clone(), make(shape));
        run(shape, "vban stream", move |activity, stop, failed| {
            network.play(source, format, packets, send, activity, stop, failed)
        })
    }
    /// Another stream at the same place has lost nothing yet.
    fn set_lost(&self, source: usize) {
        *lock(&self.lost[source].0) = [(0, 0); 60];
    }

    #[allow(clippy::too_many_arguments)]
    fn play(
        &self,
        source: usize,
        format: Format,
        packets: Receiver<Arrived>,
        mut send: InputFn,
        activity: &Activity,
        stop: &AtomicBool,
        failed: &Mutex<Option<String>>,
    ) {
        platform::audio_thread(5_000_000);
        let pairs = Arrived::pairs(format.channels);
        let mut line = Timeline::new(format.rate, pairs, now_ns());
        let mut lost = 0;
        while !stop.load(Relaxed) {
            let delay = self.delays[source].load(Relaxed) as f64 * 1e6;
            loop {
                let packet = match packets.try_recv() {
                    Ok(packet) => packet,
                    Err(TryRecvError::Empty) => break,
                    // it listens elsewhere now
                    Err(TryRecvError::Disconnected) => {
                        *lock(failed) = Some(NOTHING.into());
                        return;
                    }
                };
                if (packet.format.rate, packet.format.channels) != (format.rate, format.channels) {
                    *lock(failed) = Some("the sender changed its format".into());
                    return;
                }
                line.arrive(packet.number, packet.sound, packet.at, delay);
            }
            line.play(now_ns(), delay, |block, at| {
                activity.input(block, pairs);
                send(block, at);
            });
            if line.lost() > lost {
                self.lost[source].add(line.lost() - lost, now_ns());
                activity.lost.fetch_add(line.lost() - lost, Relaxed);
                lost = line.lost();
            }
            let wait = line.due(delay).saturating_sub(now_ns());
            // one that comes in the meantime may be due sooner, after a pause
            platform::sleep(Duration::from_nanos(wait.clamp(100_000, 5_000_000)));
        }
    }

    /// Sends what `make` fills wherever a bus goes.
    pub fn source_of(
        &self,
        bus: &str,
        rate: u32,
        channels: usize,
        make: impl FnOnce(Shape) -> OutputFn,
    ) -> Result<Running> {
        let out = lock(&self.places).get(bus).cloned().ok_or("not started yet")?;
        let mut sender = Sender::new(self.address).map_err(|e| e.to_string())?;
        let shape = Shape::new(rate, channels);
        let mut fill = make(shape);
        run(shape, "vban bus", move |activity, stop, _| {
            // even at the highest rate that's only a few packets
            let frames = rate as usize / 200;
            let mut block: Vec<Frame> = vec![[0.0; 2]; frames * shape.pairs()];
            let mut version = None;
            clock::every_block(frames, rate, stop, |now| {
                let latest = out.version.load(Relaxed);
                if version != Some(latest) {
                    version = Some(latest);
                    sender.set(&lock(&out.places));
                }
                fill(&mut block, now);
                activity.output(frames);
                sender.send(&block, channels, rate);
                let mut problem = lock(&out.problem);
                if problem.as_ref() != sender.problem() {
                    *problem = sender.problem().cloned();
                }
            });
        })
    }
}

struct Thread {
    stop: Arc<AtomicBool>,
    failed: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl Backend for Thread {
    fn failure(&mut self) -> Option<String> {
        lock(&self.failed).clone()
    }
}
impl Drop for Thread {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(
    shape: Shape,
    name: &str,
    run: impl FnOnce(&Activity, &AtomicBool, &Mutex<Option<String>>) + Send + 'static,
) -> Result<Running> {
    let (activity, stop, failed) = (Arc::new(Activity::default()), Arc::default(), Arc::default());
    let thread = {
        let (activity, stop, failed) = (activity.clone(), Arc::clone(&stop), Arc::clone(&failed));
        std::thread::Builder::new().name(name.into()).spawn(move || run(&activity, &stop, &failed))
    };
    let thread = Some(thread.map_err(|e| e.to_string())?);
    Ok(Running::new(shape, activity, Box::new(Thread { stop, failed, thread })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_lost_is_forgotten_after_a_minute() {
        let lost = Lost::default();
        let at = |second: u64| second * 1_000_000_000 + 5;
        lost.add(2, at(100));
        lost.add(1, at(100));
        lost.add(4, at(130));
        assert_eq!((lost.last_minute(at(131)), lost.last_minute(at(159)), lost.last_minute(at(160))), (7, 7, 4));
        // the same place of the list, a minute later
        lost.add(1, at(160));
        assert_eq!((lost.last_minute(at(160)), lost.last_minute(at(400))), (5, 0));
    }

    #[test]
    fn formats_have_names() {
        assert_eq!(format_name(48_000, 16, 2), "48 kHz, 16 bit, stereo");
        assert_eq!(format_name(44_100, 24, 1), "44.1 kHz, 24 bit, mono");
        assert_eq!(format_name(96_000, 32, 8), "96 kHz, 32 bit, 8 channels");
    }
}

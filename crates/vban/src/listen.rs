//! Gets all packets that come to a port, and gives them to whoever wants their stream.

use crate::{Format, Packet};
use busmix_engine::{DEVICE_PAIRS, Frame, now_ns};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

/// Without a packet for this long, a stream isn't arriving.
const GONE_NS: u64 = 1_000_000_000;
/// Streams that are listed. Anyone can send packets with any names.
const MOST: usize = 64;
/// Packets that can wait for whoever plays them: more than a second's
const WAITING: usize = 1024;

/// A stream: the name its sender gave it, and who that is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StreamId {
    pub name: String,
    pub address: Ipv4Addr,
}

/// A stream that's being sent here
#[derive(Clone, Debug, PartialEq)]
pub struct Arriving {
    pub stream: StreamId,
    pub format: Format,
}

/// A packet that came
pub struct Arrived {
    pub number: u32,
    pub format: Format,
    /// The pairs of channels of each frame, one after the other
    pub sound: Vec<Frame>,
    /// When, as in [`now_ns`]
    pub at: u64,
}

impl Arrived {
    /// How many pairs of channels are taken of a stream with so many
    pub fn pairs(channels: usize) -> usize {
        channels.div_ceil(2).min(DEVICE_PAIRS)
    }
    fn of(packet: &Packet, at: u64) -> Self {
        let (channels, pairs) = (packet.format.channels, Self::pairs(packet.format.channels));
        let mut sound = vec![[0.0; 2]; packet.frames * pairs];
        for (i, sample) in packet.samples().enumerate() {
            let (frame, channel) = (i / channels, i % channels);
            if channel < 2 * pairs {
                sound[frame * pairs + channel / 2][channel % 2] = sample;
            }
        }
        Self { number: packet.number, format: packet.format, sound, at }
    }
}

#[derive(Default)]
struct Shared {
    seen: Mutex<BTreeMap<StreamId, (Format, u64)>>,
    wanted: Mutex<Vec<(StreamId, SyncSender<Arrived>)>>,
    stop: AtomicBool,
}

/// Listens until it's dropped.
pub struct Listener {
    shared: Arc<Shared>,
    pub port: u16,
    thread: Option<JoinHandle<()>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Listener {
    /// `begin` is called on the thread that listens, to make that one quick to wake up. Port 0 is any that's free.
    pub fn start(address: Ipv4Addr, port: u16, begin: impl FnOnce() + Send + 'static) -> std::io::Result<Self> {
        let socket = UdpSocket::bind((address, port))?;
        // to notice that it should stop
        socket.set_read_timeout(Some(Duration::from_millis(100)))?;
        let port = socket.local_addr()?.port();
        let shared = Arc::new(Shared::default());
        let run = {
            let shared = shared.clone();
            move || {
                begin();
                shared.run(&socket);
            }
        };
        let thread = std::thread::Builder::new().name("vban".into()).spawn(run)?;
        Ok(Self { shared, port, thread: Some(thread) })
    }

    /// The streams that arrive now, in the order of their names
    pub fn arriving(&self) -> Vec<Arriving> {
        let now = now_ns();
        let mut seen = lock(&self.shared.seen);
        seen.retain(|_, (_, at)| now.saturating_sub(*at) < GONE_NS);
        seen.iter().map(|(stream, (format, _))| Arriving { stream: stream.clone(), format: *format }).collect()
    }
    /// The format of one of them
    pub fn format(&self, stream: &StreamId) -> Option<Format> {
        let there = lock(&self.shared.seen).get(stream).copied();
        there.filter(|(_, at)| now_ns().saturating_sub(*at) < GONE_NS).map(|(format, _)| format)
    }
    /// The packets of a stream from now on, until what's returned is dropped
    pub fn packets(&self, stream: &StreamId) -> Receiver<Arrived> {
        let (send, receive) = sync_channel(WAITING);
        lock(&self.shared.wanted).push((stream.clone(), send));
        receive
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Shared {
    fn run(&self, socket: &UdpSocket) {
        let mut bytes = [0; 2048];
        while !self.stop.load(Relaxed) {
            match socket.recv_from(&mut bytes) {
                Ok((length, SocketAddr::V4(from))) => {
                    if let Some(packet) = Packet::read(&bytes[..length]) {
                        self.take(&packet, *from.ip(), now_ns());
                    }
                }
                Ok(_) => {}
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                // such as while the network changes
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    fn take(&self, packet: &Packet, address: Ipv4Addr, at: u64) {
        let stream = StreamId { name: packet.name(), address };
        // a stream that ended makes room for others when they're listed
        let mut wanted = lock(&self.wanted);
        let is_wanted = wanted.iter().any(|(s, _)| *s == stream);
        {
            let mut seen = lock(&self.seen);
            if is_wanted || seen.len() < MOST || seen.contains_key(&stream) {
                seen.insert(stream.clone(), (packet.format, at));
            } else {
                seen.retain(|_, (_, last)| at.saturating_sub(*last) < GONE_NS);
            }
        }
        wanted.retain(|(s, send)| {
            *s != stream || !matches!(send.try_send(Arrived::of(packet, at)), Err(TrySendError::Disconnected(_)))
        });
    }
}

/// This computer's address, as others in its network see it. Nothing is sent to find out.
pub fn address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // an address that's only for examples: it's just to see which way it would go
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) if !address.is_loopback() && !address.is_unspecified() => Some(address),
        _ => None,
    }
}

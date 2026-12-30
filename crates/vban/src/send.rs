//! Sends sound to other computers.

use crate::{Format, Packet, Sample};
use busmix_engine::Frame;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

/// Where a stream goes, and what it's called there
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destination {
    pub to: SocketAddrV4,
    pub name: String,
    pub sample: Sample,
}

/// Sends the same sound to several.
pub struct Sender {
    socket: UdpSocket,
    /// With the number of the next packet, and why the last one couldn't be sent
    all: Vec<(Destination, u32, Option<String>)>,
    packet: Vec<u8>,
}

impl Sender {
    /// From an address of this computer, or from whichever fits. One from its own network can't reach another computer.
    pub fn new(from: Ipv4Addr) -> std::io::Result<Self> {
        let socket = UdpSocket::bind((from, 0))?;
        // sound that has to wait is of no use any more
        socket.set_nonblocking(true)?;
        // to a whole network, which has an address of its own
        socket.set_broadcast(true)?;
        Ok(Self { socket, all: vec![], packet: vec![] })
    }

    /// Those that stay go on without a gap.
    pub fn set(&mut self, to: &[Destination]) {
        let mut old = std::mem::take(&mut self.all);
        self.all = to
            .iter()
            .map(|d| {
                let there = old.iter().position(|(o, ..)| o == d);
                there.map_or_else(|| (d.clone(), 0, None), |at| old.swap_remove(at))
            })
            .collect();
    }

    /// Sends a block of sound, with the pairs of channels of each frame one after the other.
    pub fn send(&mut self, sound: &[Frame], channels: usize, rate: u32) {
        let pairs = channels.div_ceil(2).max(1);
        let frames = sound.len() / pairs;
        for (to, number, problem) in &mut self.all {
            let format = Format { rate, channels, sample: to.sample };
            // packets of one size, rather than full ones and a rest
            let size = frames.div_ceil(frames.div_ceil(format.most()).max(1)).max(1);
            for part in sound.chunks(size * pairs) {
                let samples = part.chunks(pairs).flat_map(|frame| frame.iter().flatten().take(channels).copied());
                Packet::write(&mut self.packet, &to.name, format, *number, samples);
                *number = number.wrapping_add(1);
                match self.socket.send_to(&self.packet, to.to) {
                    Ok(_) => *problem = None,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(e) => {
                        let reached = matches!(e.kind(), ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable);
                        let why = if reached { "can't be reached".into() } else { format!("doesn't work: {e}") };
                        *problem = Some(format!("{} {why}", to.to.ip()));
                    }
                }
            }
        }
    }

    /// Why the last packets couldn't be sent. That they could doesn't mean that anyone got them.
    pub fn problem(&self) -> Option<&String> {
        self.all.iter().find_map(|(.., problem)| problem.as_ref())
    }
}

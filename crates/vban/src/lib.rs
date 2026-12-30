//! VBAN: sound in UDP packets, as VB-Audio's Voicemeeter and others send it over a network. Nothing says when a packet
//! was sent or whether it arrived, so whoever receives has to find out the sender's pace, and do without what's lost.
//!
//! The specification: <https://vb-audio.com/Voicemeeter/VBANProtocol_Specifications.pdf>

mod listen;
mod packet;
mod send;
mod timeline;

pub use listen::{Arrived, Arriving, Listener, StreamId, address};
pub use packet::{Format, Packet, Sample, check_name, has_rate, stream_name};
pub use send::{Destination, Sender};
pub use timeline::Timeline;

/// The usual port
pub const PORT: u16 = 6980;

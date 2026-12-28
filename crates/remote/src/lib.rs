//! Lets controllers such as Bitfocus Companion set the mixer, over WebSocket. PROTOCOL.md says what they send and get.
//!
//! A slow or broken controller can't hold up the sound: this only uses what the window uses too, on threads of its own.

mod commands;
mod server;
mod settings;
mod state;

pub use server::{Client, Remote, Status};
pub use settings::{Settings, new_password};

/// Goes up when controllers made for the last one wouldn't work any more
pub const PROTOCOL: u32 = 1;

/// How this computer is reached from others, if it's in a network.
pub fn address() -> Option<std::net::IpAddr> {
    // nothing is sent: this only asks which way it would go
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    socket.local_addr().ok().map(|a| a.ip()).filter(|a| !a.is_unspecified())
}

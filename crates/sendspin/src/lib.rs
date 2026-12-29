//! Lets a strip take part in Sendspin, which plays the same sound on many devices at once: an input as a player, which
//! gets sound from a server such as Music Assistant, and a bus as a source, which sends its sound to one.
//!
//! A device waits for servers, which find it by itself. Only those it was paired with can use it.
//! This is version 1 of the protocol: <https://www.sendspin-audio.com/spec>

mod connection;
mod device;
mod keys;
mod noise;
mod time;
mod timeline;

pub use device::{Device, Host, Options, Role, Sound, Status, Volume};
pub use keys::{Paired, Secrets};
pub use timeline::RATE;

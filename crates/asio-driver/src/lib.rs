//! Busmix as an ASIO device: a library that music programs on Windows load. It has the channels that the mixer offers
//! them, and runs at the mixer's pace.
//!
//!     regsvr32 busmix_asio.dll       installs it, as administrator
//!     regsvr32 /u busmix_asio.dll    removes it
//!
//! ASIO is a registered trademark of Steinberg Media Technologies GmbH.
#![cfg(windows)]

mod device;
mod library;
mod running;

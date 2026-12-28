//! A mixer without devices or virtual ones, to try controllers with, also beside a running Busmix:
//!
//!     cargo run -p busmix-remote --example serve [port] [seconds] [meters per second]
//!
//! Only this computer can connect. Its tones aren't heard.

use busmix_io::{Config, Session};
use busmix_remote::{Remote, Settings};
use std::sync::Arc;
use std::time::Duration;

const SETUP: &str = r#"
    [[input]]
    id = "voice"
    name = "Voice"
    to = ["call", "record"]
    levels = { record = -6.0 }
    source = [{ from = { tone = 220.0 } }]
    [[input]]
    id = "music"
    name = "Music"
    gain = -10.0
    to = ["main", "call"]
    levels = { call = -18.0 }
    source = [{ from = { tone = 331.0 } }, { from = { app = "no-such-app" }, gain = -20.0 }]
    [[input]]
    id = "film"
    name = "Film"
    channels = 6
    to = ["main"]
    source = [{ from = { tone = 110.0 } }]
    [[bus]]
    id = "main"
    name = "Main"
    [[bus]]
    id = "call"
    name = "Call"
    [[bus]]
    id = "record"
    name = "Record"
"#;

fn main() {
    let mut numbers = std::env::args().skip(1).map(|a| a.parse::<u64>().expect("a number"));
    let port = numbers.next().map_or(8427, |p| p as u16);
    let seconds = numbers.next().unwrap_or(u64::MAX);
    let meters = numbers.next().map_or(10, |m| m as u32);
    let session = Arc::new(Session::start(&Config::parse(SETUP).unwrap(), None).unwrap());
    let remote = Remote::start(session, Settings { on: true, port, meters, ..Settings::default() });
    std::thread::sleep(Duration::from_millis(300));
    println!("{:?}, port {port}", remote.status());
    std::thread::sleep(Duration::from_secs(seconds));
}

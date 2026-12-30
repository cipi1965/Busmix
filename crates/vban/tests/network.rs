//! Streams between two sockets of this computer.

use busmix_engine::{Frame, now_ns};
use busmix_vban::{Destination, Format, Listener, Sample, Sender, StreamId, Timeline};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::Duration;

const HERE: Ipv4Addr = Ipv4Addr::LOCALHOST;
const PATIENCE: Duration = Duration::from_secs(10);

fn to(port: u16, name: &str, sample: Sample) -> Destination {
    Destination { to: SocketAddrV4::new(HERE, port), name: name.into(), sample }
}

#[test]
fn streams_arrive_as_they_were_sent() {
    let listener = Listener::start(HERE, 0, || {}).unwrap();
    let id = |name: &str| StreamId { name: name.into(), address: HERE };
    let (stereo, wide) = (listener.packets(&id("Stereo")), listener.packets(&id("Wide")));
    let mut sender = Sender::new(Ipv4Addr::LOCALHOST).unwrap();
    sender.set(&[to(listener.port, "Stereo", Sample::I16), to(listener.port, "Other", Sample::I16)]);
    let block: Vec<Frame> = (0..480).map(|i| [i as f32 / 1024.0, -0.5]).collect();
    sender.send(&block, 2, 48_000);
    let parts = [(); 2].map(|()| stereo.recv_timeout(PATIENCE).unwrap());
    assert_eq!([parts[0].number, parts[1].number], [0, 1]);
    assert_eq!(parts[0].format, Format { rate: 48_000, channels: 2, sample: Sample::I16 });
    assert_eq!(parts.iter().flat_map(|p| p.sound.clone()).collect::<Vec<_>>(), block);

    // 5 channels need three pairs, and more packets
    sender.set(&[to(listener.port, "Wide", Sample::I24), to(listener.port, "Stereo", Sample::I16)]);
    let block: Vec<Frame> = (0..3 * 240).map(|i| [0.25, if i % 3 == 2 { 0.0 } else { 0.5 }]).collect();
    sender.send(&block, 5, 96_000);
    let mut got = vec![];
    while got.len() < block.len() {
        got.extend(wide.recv_timeout(PATIENCE).unwrap().sound);
    }
    assert_eq!(got, block);
    // the one that stayed goes on counting
    assert_eq!(stereo.recv_timeout(PATIENCE).unwrap().number, 2);
    let names: Vec<_> = listener.arriving().into_iter().map(|a| (a.stream.name, a.format.channels)).collect();
    assert_eq!(names, [("Other".into(), 2), ("Stereo".into(), 5), ("Wide".into(), 5)]);
    assert_eq!(sender.problem(), None);
}

#[test]
fn a_port_is_only_for_one() {
    let listener = Listener::start(HERE, 0, || {}).unwrap();
    let again = Listener::start(HERE, listener.port, || {});
    assert_eq!(again.err().map(|e| e.kind()), Some(std::io::ErrorKind::AddrInUse));
    let port = listener.port;
    drop(listener);
    Listener::start(HERE, port, || {}).unwrap();
}

#[test]
fn nonsense_from_the_network_does_no_harm() {
    let listener = Listener::start(HERE, 0, || {}).unwrap();
    let socket = UdpSocket::bind((HERE, 0)).unwrap();
    let packets = listener.packets(&StreamId { name: "good".into(), address: HERE });
    let mut state = 1u32;
    let mut random = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    };
    for length in 0..600 {
        let mut bytes: Vec<u8> = (0..length).map(|_| random()).collect();
        if let Some(start) = bytes.get_mut(..4) {
            start.copy_from_slice(b"VBAN");
        }
        socket.send_to(&bytes, (HERE, listener.port)).unwrap();
        std::thread::sleep(Duration::from_micros(50));
    }
    let mut sender = Sender::new(Ipv4Addr::LOCALHOST).unwrap();
    sender.set(&[to(listener.port, "good", Sample::F32)]);
    sender.send(&[[0.5; 2]; 100], 2, 44_100);
    let arrived = packets.recv_timeout(PATIENCE).unwrap();
    assert_eq!((arrived.sound.len(), arrived.sound[0]), (100, [0.5; 2]));
    assert!(listener.arriving().len() <= 64);
    let mut line = Timeline::new(44_100, 1, now_ns());
    line.arrive(arrived.number, arrived.sound, arrived.at, 5e6);
    assert!(line.due(5e6) > 0);
}

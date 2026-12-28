//! Programs that work in periods of their own size with a mixer that has blocks of its own, sample by sample.

use busmix_daw_link::*;
use busmix_engine::*;
use std::sync::Arc;

const RATE: u32 = 48_000;

fn names(strip: &str, count: u32) -> Vec<Name> {
    (1..=count).map(|number| Name { strip: strip.into(), number }).collect()
}

/// A mixer whose bus 0 has a ramp from a feed, and goes to programs. Its bus 1 has what they play, and is the output.
struct Rig {
    engine: Engine,
    patch: Patch,
    _controls: Arc<Controls>,
    server: Option<Server>,
    memory: Arc<Memory>,
    ramp: Sender,
    sent: u64,
    /// Channels 1 and 2 of what programs play
    heard: Vec<Frame>,
}

impl Rig {
    fn new() -> Self {
        let controls = Arc::new(Controls::default());
        let (engine, mut patch) = engine(RATE, controls.clone());
        let (ramp, feed) = direct(RATE, 1);
        patch.feed(0, Some(feed)).unwrap();
        patch.source(0, Some((0, 0, Tap::from_device(&[0, 1], 2)))).unwrap();
        patch.source(1, Some((1, 1, Tap::from_device(&[2, 3], 2)))).unwrap();
        controls.open_bus(0);
        controls.open_bus(1);
        controls.inputs[0].route(0, true);
        controls.inputs[1].route(1, true);
        // the second output of a bus works like the first
        patch.bus(BUSES, Some((BUSES, Tap::to_device(2, &[4, 5])))).unwrap();
        patch.bus(1, Some((0, Tap::to_device(2, &[0, 1])))).unwrap();
        let memory = Arc::new(Memory::private().unwrap());
        let server = Server::new(memory.clone());
        server.set(RATE, &names("Session", 4), &names("Recording", 6)).unwrap();
        let mut rig =
            Self { engine, patch, _controls: controls, server: Some(server), memory, ramp, sent: 0, heard: vec![] };
        rig.connect();
        rig
    }
    fn server(&self) -> &Server {
        self.server.as_ref().unwrap()
    }
    fn connect(&mut self) {
        let (supply, drain) = self.server().ends();
        self.patch.supply(1, supply).unwrap();
        self.patch.drain(BUSES, drain).unwrap();
    }
    fn block(&mut self, frames: usize) {
        let from = self.sent;
        self.ramp.push((0..frames).map(|i| sample(from + i as u64)), 0);
        self.sent += frames as u64;
        let mut out = vec![[0.0; 2]; frames];
        self.engine.render(Some(0), &mut out, 1, 0);
        self.heard.extend(out);
    }
}

/// Different at every moment for a long time
fn sample(at: u64) -> Frame {
    let x = (at % 65_536 + 1) as f32 / 131_072.0;
    [x, -x]
}

/// Plays back what it records, on the channels the mixer listens to.
fn work(period: &mut Period, size: usize) {
    let mut buffer = [vec![0.0; size], vec![0.0; size]];
    for (side, buffer) in buffer.iter_mut().enumerate() {
        period.read(4 + side, buffer.iter_mut().map(|to| |s| *to = s));
    }
    for channel in 0..4 {
        let silent = channel < 2;
        period.write(channel, buffer[channel % 2].iter().map(|s| if silent { 0.7 } else { *s }));
    }
    period.finish();
}

fn join(r: &Rig) -> Arc<Client> {
    Arc::new(Client::new(r.memory.clone()).unwrap())
}

#[test]
fn programs_get_and_send_every_sample() {
    type Blocks = fn(usize) -> usize;
    let uneven: Blocks = |i| [440, 441, 441][i % 3];
    let bursts: Blocks = |i| if i % 7 == 6 { 960 } else { 480 };
    let blocks: [(&str, Blocks); 5] =
        [("128", |_| 128), ("480", |_| 480), ("4096", |_| 4096), ("uneven", uneven), ("bursts", bursts)];
    for (name, block) in &blocks {
        for size in [32, 128, 256, 441, 480, 2048] {
            for spare in [false, true] {
                let mut r = Rig::new();
                // it knows the engine's blocks when it starts
                (0..14).for_each(|i| r.block(block(i)));
                let client = join(&r);
                assert_eq!(client.table().inputs, names("Recording", 6));
                let mut period = client.start(size, spare).unwrap();
                let (start, delay) = (r.sent as usize, period.delay() as usize);
                for i in 14..14 + 60_000 / block(0) {
                    r.block(block(i));
                    while period.is_due() {
                        work(&mut period, size);
                    }
                }
                assert_eq!(r.server().late(), 0, "{name} {size}");
                assert_eq!(period.delay() as usize, delay);
                // it begins with a whole block, and fades in for a moment
                let settled = start + delay + block(6) + 4000;
                for (at, got) in r.heard.iter().enumerate().skip(settled) {
                    let wanted = sample((at - delay) as u64);
                    assert!(
                        (got[0] - wanted[0]).abs() < 1e-6 && (got[1] - wanted[1]).abs() < 1e-6,
                        "{name} {size} {at} {settled}: {got:?} {wanted:?}"
                    );
                }
                assert!(r.heard.len() > settled + 10_000);
            }
        }
    }
}

#[test]
fn the_delay_is_one_buffer_each_way_if_all_have_the_same() {
    for size in [128, 256, 480] {
        let mut r = Rig::new();
        r.block(size);
        let client = join(&r);
        assert_eq!(client.start(size, false).unwrap().delay(), 2 * size as u64);
        assert_eq!(client.start(size, true).unwrap().delay(), 3 * size as u64);
        // a whole period to work
        assert_eq!(client.start(2 * size, false).unwrap().delay(), 4 * size as u64);
        assert_eq!(client.start(size / 2, false).unwrap().delay(), size as u64);
    }
}

#[test]
fn several_programs_are_mixed_and_one_that_hangs_is_silent() {
    let mut r = Rig::new();
    r.block(256);
    let clients = [join(&r), join(&r)];
    let [mut a, mut b] = clients.each_ref().map(|c| c.start(256, false).unwrap());
    let play = |p: &mut Period, level: f32| {
        while p.is_due() {
            (0..4).for_each(|c| p.write(c, std::iter::repeat_n(level, 256)));
            p.finish();
        }
    };
    let last = |r: &Rig| r.heard.last().unwrap()[0];
    for _ in 0..40 {
        r.block(256);
        play(&mut a, 0.25);
        play(&mut b, 0.5);
    }
    assert!((last(&r) - 0.75).abs() < 1e-6);
    // the second one doesn't answer
    for _ in 0..200 {
        r.block(256);
        play(&mut a, 0.25);
    }
    assert!((last(&r) - 0.25).abs() < 1e-6);
    assert!(r.server().late() > 100);
    // and comes back, long after what it missed is gone
    for _ in 0..10 {
        r.block(256);
        play(&mut a, 0.25);
        play(&mut b, 0.5);
    }
    assert!((last(&r) - 0.75).abs() < 1e-6);
    assert_eq!(r.server().programs(), 2);
    drop(b);
    assert_eq!(r.server().programs(), 1);
    drop(a);
    drop(clients);
    r.block(256);
    assert_eq!(last(&r), 0.0);
    let all: Vec<_> = (0..CLIENTS).map(|_| join(&r)).collect();
    assert!(Client::new(r.memory.clone()).is_err());
    drop(all);
    assert!(Client::new(r.memory.clone()).is_ok());
}

#[test]
fn a_mixer_that_starts_again_goes_on() {
    let mut r = Rig::new();
    r.block(480);
    let client = join(&r);
    let mut period = client.start(480, false).unwrap();
    let play = |r: &mut Rig, period: &mut Period| {
        for _ in 0..20 {
            r.block(480);
            while period.is_due() {
                work(period, 480);
            }
        }
        r.heard.last().unwrap()[0]
    };
    assert!(play(&mut r, &mut period) != 0.0);
    let clock = client.clock();
    // the same setup: nothing has to be started again
    r.server = None;
    r.server = Some(Server::new(r.memory.clone()));
    r.server().set(RATE, &names("Session", 4), &names("Recording", 6)).unwrap();
    r.connect();
    assert!(!client.is_outdated() && client.clock() == clock);
    assert!(play(&mut r, &mut period) != 0.0);
    // another one: this program is silent until it has started again
    r.server().set(RATE, &names("Session", 4), &names("Rec", 6)).unwrap();
    assert!(client.is_outdated());
    assert_eq!(play(&mut r, &mut period), 0.0);
    drop(period);
    drop(client);
    let client = join(&r);
    assert_eq!(client.table().inputs[5], Name { strip: "Rec".into(), number: 6 });
    let mut period = client.start(480, false).unwrap();
    assert!(play(&mut r, &mut period) != 0.0);
    assert!(r.server().set(RATE, &names("Too many", 65), &[]).is_err());
    // without anything to use, or without a mixer, programs are told why
    drop(period);
    drop(client);
    r.server().set(RATE, &[], &[]).unwrap();
    assert!(Client::new(r.memory.clone()).err().unwrap().contains("for DAWs"));
    let memory = r.memory.clone();
    r.server = None;
    assert!(Client::new(memory).err().unwrap().contains("isn't running"));
}

#[test]
fn the_delay_follows_the_engines_blocks() {
    let mut r = Rig::new();
    r.block(480);
    let client = join(&r);
    let mut period = client.start(128, false).unwrap();
    assert_eq!(period.delay(), 128 + 480 - 32);
    let run = |r: &mut Rig, period: &mut Period, blocks: usize, frames: usize| {
        for _ in 0..blocks {
            r.block(frames);
            while period.is_due() {
                work(period, 128);
            }
        }
    };
    run(&mut r, &mut period, 20, 480);
    // another device: smaller blocks
    r.server().forget_blocks();
    run(&mut r, &mut period, 500, 128);
    assert_eq!(period.delay(), 2 * 128);
    let late = r.server().late();
    let from = r.heard.len();
    run(&mut r, &mut period, 100, 128);
    for (at, got) in r.heard.iter().enumerate().skip(from) {
        assert!((got[0] - sample(at as u64 - 2 * 128)[0]).abs() < 1e-6, "{at}");
    }
    // and larger ones at once
    run(&mut r, &mut period, 20, 1024);
    assert_eq!(period.delay(), 1024);
    assert!(r.server().late() <= late + 2);
}

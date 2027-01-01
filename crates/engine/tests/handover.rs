//! Simulated devices that take turns at running the engine, and go away.

use busmix_engine::{Baton, Conductor, Controls, Frame, NOBODY, Player, Tap, engine, link_wide};
use std::f64::consts::TAU;
use std::sync::{Arc, Mutex};

const RATE: u32 = 48_000;
const HZ: f64 = 440.0;

struct Device {
    player: Player,
    rate: u32,
    block: usize,
    /// How far its clock is off
    ppm: f64,
    next: f64,
    from: f64,
    until: f64,
    /// Comes this much later, every 50th time
    late: f64,
    /// What the last one was late
    owed: f64,
    count: u64,
    heard: Vec<(f64, f32)>,
}

struct Room {
    baton: Arc<Baton>,
    conductor: Arc<Mutex<Conductor>>,
    devices: Vec<Device>,
    now: f64,
    stand_in: f64,
    /// The input's device
    sender: busmix_engine::Sender,
    sent: u64,
    /// The stand-in takes this long to wake up
    slow: f64,
}

fn ns(seconds: f64) -> u64 {
    (seconds * 1e9) as u64
}

impl Room {
    /// Devices with these rates and blocks, all with the same bus.
    fn new(devices: &[(u32, usize)]) -> Self {
        let controls = Arc::new(Controls::default());
        controls.open_bus(0);
        controls.inputs[0].route(0, true);
        let (engine, mut patch) = engine(RATE, controls.clone());
        let baton = Arc::new(Baton::default());
        let start = 1.0;
        let conductor = Arc::new(Mutex::new(Conductor::new(engine, RATE, baton.clone(), ns(start))));
        let (sender, receiver) = link_wide(RATE, RATE, 1);
        let all = [0, 1];
        patch.feed(0, Some(receiver)).unwrap();
        patch.source(0, Some((0, 0, Tap::from_device(&all, 2)))).unwrap();
        let device = |(i, (rate, block)): (usize, &(u32, usize))| {
            let (sender, receiver) = link_wide(RATE, *rate, 1);
            patch.output(i, Some(sender)).unwrap();
            // the first output of the bus, then the second one
            patch.bus(i * busmix_engine::BUSES, Some((i, Tap::to_device(2, &all)))).unwrap();
            Device {
                player: Player::new(i as u64 + 1, i, (RATE, *rate), receiver, conductor.clone(), baton.clone()),
                rate: *rate,
                block: *block,
                ppm: 40.0 * i as f64 - 30.0,
                next: start + 0.0031 * (i + 1) as f64,
                from: 0.0,
                until: f64::MAX,
                late: 0.0,
                owed: 0.0,
                count: 0,
                heard: vec![],
            }
        };
        let devices = devices.iter().enumerate().map(device).collect();
        // it stays as it is
        std::mem::forget(patch);
        Self { baton, conductor, devices, now: start, stand_in: start, sender, sent: 0, slow: 0.0002 }
    }

    fn run(&mut self, seconds: f64) {
        let until = self.now + seconds;
        loop {
            let input = 1.0 + (self.sent + 480) as f64 / RATE as f64;
            let device = (0..self.devices.len()).min_by(|a, b| self.devices[*a].next.total_cmp(&self.devices[*b].next));
            let device = device.unwrap();
            self.now = input.min(self.devices[device].next).min(self.stand_in);
            if self.now > until {
                return;
            }
            if self.now == input {
                let tone = |i| ((((self.sent + i) as f64 * HZ / RATE as f64).fract() * TAU).sin() * 0.25) as f32;
                let block: Vec<Frame> = (0..480).map(|i| [tone(i); 2]).collect();
                self.sender.push(block.into_iter(), ns(self.now));
                self.sent += 480;
            } else if self.now == self.stand_in {
                let next = self.conductor.lock().unwrap().stand_in(ns(self.now));
                self.stand_in = (next as f64 / 1e9).max(self.now) + self.slow;
            } else {
                let d = &mut self.devices[device];
                if (d.from..d.until).contains(&self.now) {
                    let mut out = vec![[0.0; 2]; d.block];
                    d.player.play(&mut out, ns(self.now));
                    d.heard.extend(out.iter().enumerate().map(|(i, f)| (self.now + i as f64 / d.rate as f64, f[0])));
                }
                d.count += 1;
                let after = if d.count.is_multiple_of(50) { d.late } else { 0.0 };
                let before = std::mem::replace(&mut d.owed, after);
                d.next += d.block as f64 / (d.rate as f64 * (1.0 + d.ppm / 1e6)) - before + after;
            }
        }
    }

    /// What a device played since the last time: the longest silence in ms, and the samples that don't go on with the
    /// tone.
    fn heard(&mut self, device: usize) -> (f64, usize) {
        let d = &mut self.devices[device];
        let heard = std::mem::take(&mut d.heard);
        let k = (2.0 * (HZ / d.rate as f64 * TAU).cos()) as f32;
        let wrong = heard.windows(3).filter(|w| (k * w[1].1 - w[0].1 - w[2].1).abs() > 0.0005).count();
        let (mut last, mut longest) = (heard[0].0, 0.0f64);
        for (at, _) in heard.iter().filter(|(_, x)| x.abs() > 0.01) {
            longest = longest.max(at - last);
            last = *at;
        }
        ((longest.max(heard[heard.len() - 1].0 - last)) * 1e3, wrong)
    }
    fn leads(&self, device: usize) -> bool {
        self.baton.leader() == device as u64 + 1
    }
    fn steady(&mut self) {
        self.run(3.0);
        (0..self.devices.len()).for_each(|i| _ = self.heard(i));
    }
}

/// Nothing at all is different for who plays from a link.
const UNNOTICED: usize = 0;

#[test]
fn a_leader_hands_over_unnoticed() {
    for devices in [[(48_000, 480), (48_000, 480), (48_000, 480)], [(44_100, 441), (48_000, 480), (96_000, 960)]] {
        let mut room = Room::new(&devices);
        room.baton.pass_to(1);
        room.steady();
        assert!(room.leads(0));
        for next in [1, 2, 0, 1] {
            room.run(1.0);
            let before: Vec<_> = (0..3).map(|i| room.heard(i)).collect();
            assert!(before.iter().all(|h| h.0 < 1.5 && h.1 == 0), "{before:?}");
            let led = (0..3).find(|i| room.leads(*i)).unwrap();
            room.baton.pass_to(next as u64 + 1);
            room.run(1.0);
            assert!(room.leads(next));
            for i in 0..3 {
                let (silence, wrong) = room.heard(i);
                assert!(silence < 1.5, "{devices:?}: {i} is silent for {silence} ms");
                // the two that change go from one to the other, which is a little sooner or later
                let (changes, most) = (i == led || i == next, (devices[i].0 as usize * 40) / 1000);
                assert!(wrong <= if changes { most } else { UNNOTICED }, "{devices:?}: {wrong} wrong samples of {i}");
            }
        }
        assert_eq!(room.baton.missed(), 0);
    }
}

#[test]
fn nobody_notices_a_leader_that_is_gone() {
    for block in [64, 128, 480, 1024] {
        for after in [0.0, 0.0007, 0.0049, 0.0093] {
            let mut room = Room::new(&[(48_000, block), (48_000, block), (48_000, 480)]);
            room.baton.pass_to(1);
            room.steady();
            room.devices[0].until = room.now + after;
            // nobody has found out yet
            room.run(0.7);
            for i in [1, 2] {
                let (silence, wrong) = room.heard(i);
                assert!(silence < 1.5 && wrong == UNNOTICED, "{block}: {i} is silent for {silence} ms, {wrong} wrong");
            }
            room.baton.leave(1);
            assert_eq!(room.baton.leader(), NOBODY);
            room.run(0.2);
            room.baton.pass_to(2);
            room.run(1.0);
            assert!(room.leads(1));
            assert_eq!(room.heard(2).1, UNNOTICED, "{block}");
            let (silence, wrong) = room.heard(1);
            assert!(silence < 1.5 && wrong < 2000, "{block}: silent for {silence} ms, {wrong} wrong");
        }
    }
}

#[test]
fn a_leader_that_is_late_misses_nothing() {
    let mut room = Room::new(&[(48_000, 480), (48_000, 480)]);
    room.baton.pass_to(1);
    room.steady();
    room.devices[0].late = 0.004;
    room.run(5.0);
    assert!(room.baton.missed() >= 5, "{}", room.baton.missed());
    assert_eq!((room.heard(0).1, room.heard(1).1), (0, 0));
}

/// Another way to get the same sound takes over, such as a new recording of an application.
#[test]
fn a_source_changes_its_feed_without_a_click() {
    let controls = Arc::new(Controls::default());
    controls.open_bus(0);
    controls.inputs[0].route(0, true);
    let (mut engine, mut patch) = engine(RATE, controls);
    let tap = || Tap::from_device(&[0, 1], 2);
    let (mut old, receiver) = link_wide(RATE, RATE, 1);
    patch.feed(3, Some(receiver)).unwrap();
    patch.source(0, Some((0, 3, tap()))).unwrap();
    patch.bus(0, Some((0, Tap::to_device(2, &[0, 1])))).unwrap();
    let (mut new, mut waiting) = (None, None);
    let mut heard = vec![];
    for n in 0..300u64 {
        let now = ns(1.0 + n as f64 * 0.01);
        // slow enough to be alike wherever they are
        let tone = |i| ((((n * 480 + i) as f64 * 20.0 / RATE as f64).fract() * TAU).sin() * 0.25 + 0.4) as f32;
        let block: Vec<Frame> = (0..480).map(|i| [tone(i); 2]).collect();
        old.push(block.iter().copied(), now);
        if n == 100 {
            let (sender, receiver) = link_wide(RATE, RATE, 1);
            (new, waiting) = (Some(sender), Some(receiver));
        }
        if let Some(new) = &mut new {
            new.push(block.iter().copied(), now);
        }
        if n == 110 {
            patch.feed(1, waiting.take()).unwrap();
            patch.source(0, Some((0, 1, tap()))).unwrap();
        }
        if n == 120 {
            patch.feed(3, None).unwrap();
        }
        let mut out = vec![[0.0; 2]; 480];
        engine.render(Some(0), &mut out, 1, now + 3_000_000);
        heard.extend(out.iter().map(|f| f[0]));
    }
    let heard = &heard[480 * 50..];
    let step = heard.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
    assert!(step < 0.004, "a step of {step}");
    let least = heard.iter().copied().fold(1.0, f32::min);
    assert!(least > 0.1, "it went down to {least}");
}

#[test]
fn links_make_room_for_larger_blocks() {
    let mut room = Room::new(&[(48_000, 64), (48_000, 1024), (48_000, 480)]);
    room.baton.pass_to(1);
    room.steady();
    room.baton.expect(1024);
    room.run(8.0);
    assert!(room.leads(0));
    (0..3).for_each(|i| _ = room.heard(i));
    room.baton.pass_to(2);
    room.run(2.0);
    assert!(room.leads(1));
    assert_eq!(room.heard(2).1, UNNOTICED);
    assert!(room.heard(0).0 < 1.5 && room.heard(1).0 < 1.5);
    // and back: that needs no room
    room.baton.pass_to(1);
    room.run(20.0);
    assert!(room.leads(0));
    assert!((0..3).all(|i| room.heard(i).0 < 1.5));
}

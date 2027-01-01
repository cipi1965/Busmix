//! Undo, scenes, presets and controls, without any device.

use busmix_io::{Bus, Config, Control, Does, From, Input, Preset, Session, Source, Strip};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const SETUP: &str = r#"
    [[input]]
    id = "mic"
    name = "Microphone"
    to = ["call"]
    source = [{ from = { tone = 440.0 } }]
    [[input]]
    id = "music"
    name = "Music"
    to = ["out", "call"]
    levels = { call = -12.0 }
    ducking = { on = true, listens_to = ["mic"], acts_on = ["call"] }
    source = [{ from = { tone = 220.0 } }, { from = { tone = 330.0 }, gain = -3.0 }]
    [[bus]]
    id = "out"
    name = "Speakers"
    device = "nothing"
    [[bus]]
    id = "call"
    name = "Call"
    to = ["rec"]
    [[bus]]
    id = "rec"
    name = "Recording"
"#;

fn start() -> Session {
    Session::start(&Config::parse(SETUP).unwrap(), None).unwrap()
}
/// Does something as a person would, and returns the setup before.
fn step(s: &Session, what: impl FnOnce()) -> Config {
    let before = s.config();
    s.begin();
    what();
    s.end(None);
    before
}
fn undo_name(s: &Session) -> String {
    s.steps()[0].clone().unwrap_or_default()
}

#[test]
fn each_step_is_undone_and_done_again() {
    let s = start();
    let c = s.controls().clone();
    let first = s.config();
    type Change<'a> = (&'a str, Box<dyn Fn() + 'a>);
    let changes: Vec<Change> = vec![
        ("Level of Music", Box::new(|| c.inputs[1].level.set_db(-7.0))),
        ("Mute Speakers", Box::new(|| c.buses[0].level.mute.store(true, Relaxed))),
        ("Where Music goes", Box::new(|| c.inputs[1].route(0, false))),
        ("Equalizer of Call", Box::new(|| c.buses[1].effects.equalizer.mid_gain.set(5.0))),
        (
            "Delay of Speakers",
            Box::new(|| {
                c.buses[0].lag.all.set(30.0);
                s.set_delayed(0, true);
            }),
        ),
        ("Name of Meeting", Box::new(|| s.rename_bus(1, "Meeting").unwrap())),
        ("Channels of Music", Box::new(|| s.set_channels(Strip::Input(1), 6).unwrap())),
        ("Remove Meeting", Box::new(|| s.remove_bus(1))),
        ("Remove Microphone", Box::new(|| s.remove_input(0))),
        ("Sources of Music", Box::new(|| s.remove_source(1))),
        ("Add New", Box::new(|| assert!(s.add_bus(&Bus::new("new".into(), "New".into())).is_ok()))),
    ];
    let count = changes.len();
    let mut before = vec![];
    for (name, change) in &changes {
        before.push(step(&s, change));
        assert_eq!(undo_name(&s), *name);
    }
    let last = s.config();
    // as in the file, which is easier to compare by eye
    let text = |c: &Config| toml::to_string(c).unwrap();
    for (before, (name, _)) in before.iter().zip(&changes).rev() {
        s.undo().unwrap();
        assert!(s.config() == *before, "{name}\n{}\n---\n{}", text(&s.config()), text(before));
    }
    assert_eq!(s.config(), first);
    assert_eq!(s.steps()[0], None);
    s.undo().unwrap();
    for _ in 0..count {
        s.redo().unwrap();
    }
    assert_eq!(s.config(), last);
    assert_eq!(s.steps()[1], None);
}

#[test]
fn only_what_was_changed_is_undone() {
    let s = start();
    let c = s.controls();
    step(&s, || c.inputs[0].level.set_db(-10.0));
    step(&s, || s.remove_bus(2));
    // by a controller
    c.inputs[1].level.set_db(-20.0);
    s.add_input(&Input::new("late".into(), "Late".into())).unwrap();
    s.undo().unwrap();
    s.undo().unwrap();
    let now = s.config();
    assert_eq!((now.inputs[0].gain, now.inputs[1].gain, now.inputs.len()), (0.0, -20.0, 3));
    assert_eq!((now.buses.len(), &now.buses[1].to[..]), (3, &["rec".to_owned()][..]));
    // nothing changed, so there's no step, and a new one ends what could be done again
    step(&s, || {});
    assert!(s.steps()[0].is_none() && s.steps()[1].is_some());
    step(&s, || c.inputs[0].solo.store(true, Relaxed));
    assert_eq!(s.steps(), [Some("Solo Microphone".into()), None]);
    // of a strip that somebody else has removed meanwhile
    s.remove_input(0);
    s.undo().unwrap();
    assert_eq!(s.config().inputs.len(), 2);
}

#[test]
fn undo_keeps_what_plays() {
    let s = start();
    let before = s.layout();
    step(&s, || s.controls().inputs[1].level.set_db(-7.0));
    step(&s, || assert!(s.add_source(1, &Source::new(From::Tone(550.0))).is_ok()));
    s.undo().unwrap();
    s.undo().unwrap();
    // the same places, so nothing was opened again
    assert_eq!((s.layout().inputs, s.layout().buses), (before.inputs, before.buses));
}

#[test]
fn a_scene_sets_what_it_should() {
    let s = start();
    let c = s.controls();
    let show = s.add_scene("Show").unwrap();
    assert!(!s.is_scene_changed());
    c.inputs[0].level.mute.store(true, Relaxed);
    c.inputs[1].level.set_db(-30.0);
    c.inputs[1].route(0, false);
    c.inputs[1].effects.compressor.on.store(true, Relaxed);
    assert!(s.is_scene_changed());
    let pause = s.add_scene("Break").unwrap();
    s.set_scene(&pause, |p| p.effects = false).unwrap();

    s.choose_scene(&show).unwrap();
    let now = s.config();
    assert!(!now.inputs[0].mute && now.inputs[1].gain == 0.0 && !now.inputs[1].compressor.on);
    assert_eq!(now.inputs[1].to, ["out", "call"]);
    assert!(!s.is_scene_changed() && now.scenes[0].chosen && !now.scenes[1].chosen);
    s.choose_scene(&pause).unwrap();
    let now = s.config();
    assert!(now.inputs[0].mute && now.inputs[1].gain == -30.0 && !now.inputs[1].compressor.on, "no effects");
    assert_eq!(now.inputs[1].to, ["call"]);
    // in one step, whoever wanted it
    assert_eq!(undo_name(&s), "Scene Break");
    s.undo().unwrap();
    assert!(s.config().scenes[0].chosen && s.config().inputs[1].gain == 0.0);

    // strips that came later stay as they are, and so do ways to them
    let late = s.add_bus(&Bus::new("late".into(), "Late".into())).unwrap();
    c.inputs[0].route(late, true);
    c.buses[late].level.set_db(-5.0);
    s.remove_bus(2);
    s.next_scene().unwrap();
    let now = s.config();
    assert_eq!((&now.inputs[0].to[..], now.buses[2].gain), (&["call".to_owned(), "late".into()][..], -5.0));
    s.next_scene().unwrap();
    assert!(s.config().scenes[0].chosen);

    // it's all in the file
    let text = toml::to_string(&s.config()).unwrap();
    assert_eq!(Config::parse(&text).unwrap(), s.config());
    s.remove_scene(&show);
    s.remove_scene(&pause);
    assert!(s.next_scene().is_err() && s.choose_scene(&show).is_err());
}

#[test]
fn levels_of_a_scene_fade() {
    let s = start();
    let c = s.controls();
    let loud = s.add_scene("Loud").unwrap();
    c.inputs[0].level.set_db(-40.0);
    c.inputs[1].level.set_db(-40.0);
    s.set_scene(&loud, |l| l.fade = 0.6).unwrap();
    s.choose_scene(&loud).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let half = c.inputs[1].level.db();
    assert!((-39.9..-0.1).contains(&half), "{half}");
    // what's saved meanwhile is where it goes
    assert_eq!(s.config().inputs[1].gain, 0.0);
    // who takes a fader has it
    c.inputs[0].level.set_db(-15.0);
    assert_eq!(s.config().inputs[0].gain, -15.0);
    std::thread::sleep(Duration::from_millis(800));
    assert!((c.inputs[1].level.db(), c.inputs[0].level.db()) == (0.0, -15.0));
    // and back at once, also during a fade
    c.inputs[1].level.set_db(-40.0);
    s.choose_scene(&loud).unwrap();
    s.undo().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(s.config().inputs[1].gain, -40.0);
    assert!((c.inputs[1].level.db() + 40.0).abs() < 0.01);
}

#[test]
fn a_preset_is_for_other_strips_too() {
    let s = start();
    let c = s.controls();
    let (mic, music, bus) = (Strip::Input(0), Strip::Input(1), Strip::Bus(1));
    c.inputs[0].effects.gate.on.store(true, Relaxed);
    c.inputs[0].effects.equalizer.mid_gain.set(4.0);
    let preset = Preset::of(mic, c);
    let text = toml::to_string(&preset).unwrap();
    assert_eq!(toml::from_str::<Preset>(&text).unwrap(), preset);
    assert!(preset.is_on(mic, c) && !preset.is_on(music, c));
    let before = s.config();
    s.set_effects(music, "Voice", &preset).unwrap();
    s.set_effects(bus, "Voice", &preset).unwrap();
    assert!(preset.is_on(music, c) && preset.is_on(bus, c));
    let now = s.config();
    assert!(now.inputs[1].gate.on && now.buses[1].equalizer.mid_gain == 4.0);
    assert_eq!(now.inputs[1].ducking, before.inputs[1].ducking);
    assert_eq!(undo_name(&s), "Preset Voice");
    s.undo().unwrap();
    s.undo().unwrap();
    assert_eq!(s.config(), before);
}

#[test]
fn controls_do_what_they_say() {
    let s = start();
    let id = |id: &str| id.to_owned();
    let muted = || s.controls().inputs[0].level.mute.load(Relaxed);
    s.press(&Does::Mute(id("mic")), true).unwrap();
    s.press(&Does::Mute(id("mic")), false).unwrap();
    assert!(muted());
    s.press(&Does::Heard(id("mic")), true).unwrap();
    assert!(!muted());
    s.press(&Does::Heard(id("mic")), false).unwrap();
    assert!(muted());
    s.press(&Does::Send(id("mic"), id("out")), true).unwrap();
    assert!(s.controls().inputs[0].routed(0));
    assert!(s.press(&Does::Send(id("rec"), id("call")), true).is_err(), "it would come back");
    s.press(&Does::Quieter(id("call")), true).unwrap();
    assert!((s.controls().buses[1].level.db() + 2.0).abs() < 0.01);
    let scene = s.add_scene("Show").unwrap();
    let all = [Does::Scene(scene.clone()), Does::Mute(id("mic")), Does::Send(id("music"), id("rec")), Does::NextScene];
    let named: Vec<_> = all.iter().map(|d| d.text(&s.layout())).collect();
    assert_eq!(named, ["Scene Show", "Mute Microphone", "Music goes to Recording", "Next scene"]);
    s.set_controls(all.map(|does| Control { does, key: Some("ctrl-alt-m".into()), midi: None }).into());
    let text = toml::to_string(&s.config()).unwrap();
    assert_eq!(Config::parse(&text).unwrap(), s.config());
    // they go with what they're about, and come back with it
    step(&s, || s.remove_bus(2));
    assert_eq!(s.config().controls.len(), 3);
    s.undo().unwrap();
    assert_eq!(s.config().controls.len(), 4);
    s.remove_scene(&scene);
    assert_eq!(s.config().controls.len(), 3);
}

/// What the guide says about the file has to be right.
#[test]
fn the_guide_shows_controls_that_work() {
    let guide = include_str!("../../../docs/guide.md");
    let start = guide.find("[[control]]").unwrap();
    let text = &guide[start..start + guide[start..].find("```").unwrap()];
    let strips = "input = [{ id = 'mic', name = 'Mic' }, { id = 'music', name = 'Music' }]\n\
                  bus = [{ id = 'call', name = 'Call' }]\n";
    let config = Config::parse(&format!("{strips}{text}")).unwrap();
    assert_eq!((config.controls.len(), config.midi.sends_back.len()), (4, 1));
}

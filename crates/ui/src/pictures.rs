//! Draws the window into pictures, without showing it: `cargo run --features pictures -- <folder>`.

use crate::effects::{Dial, Reach};
use crate::login;
use crate::mixer::{End, Fader, List, Mixer};
use crate::typing::Value;
use crate::updates;
use busmix_io::engine::{Cell, Mix};
use busmix_io::{
    App, Bus, Config, Control, DetourPlace, Does, FileKind, Listener, Measure, Midi, Paired, Recorder, Session, Signal,
    Strip,
};
use gpui::{AppContext, Bounds, Context, HeadlessAppContext, Point, Window, WindowBounds, px, size};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// Applications that this computer may not have
fn hearing(name: &str, mixer: &mut Mixer) {
    let on = name.starts_with("hearing");
    let all = [("discord", "Discord"), ("zoom", "Zoom"), ("chrome", "Google Chrome"), ("telegram", "Telegram")];
    for (bus, app) in [(1, 0), (1, 1), (2, 2)] {
        let _ = mixer.session.set_heard_by(bus, all[app].0, on);
    }
    if !on {
        return;
    }
    mixer.app_names = all.iter().map(|(id, name)| ((*id).into(), (*name).into())).collect();
    let listener =
        |app: usize, hears: Vec<String>| Listener { app: all[app].0.into(), others: hears.is_empty(), hears };
    let bus = mixer.session.layout().bus(1).map(|b| b.id.clone());
    mixer.pretend_listeners = Some(vec![listener(0, bus.into_iter().collect()), listener(1, vec![])]);
    let app = |(id, name): &(&str, &str)| App { id: (*id).into(), name: (*name).into(), playing: false, regular: true };
    if let Some(menu) = &mut mixer.menu {
        menu.found = Some((vec![], all.iter().map(app).collect()));
    }
}

pub fn draw(folder: &Path) -> busmix_io::Result<()> {
    // away from the plugins that this computer's mixer knows; nothing else runs yet
    unsafe { std::env::set_var("BUSMIX_HOME", folder.join("home")) }
    let render = gpui_platform::current_headless_renderer;
    let mut cx = HeadlessAppContext::with_platform(gpui_platform::bench_text_system(), Arc::new(()), render);
    let session = Session::start(&Config::parse(include_str!("../pictures.toml"))?, None)?;
    let window = cx.open_window(size(px(1560.), px(664.)), |window, cx| {
        cx.new(|cx| {
            let mut mixer = Mixer::new(session, None, false, cx);
            mixer.show_in(window, cx);
            mixer
        })
    });
    let window = window.map_err(|e| e.to_string())?;
    let stream = window.update(&mut cx, |m, _, _| m.layout.input(5).map(|i| i.sources[0].index)).ok().flatten();
    let paired = format!("server = 's'\nname = 'Music Assistant'\nkey = '{}'", "A".repeat(43));
    for (name, list) in [
        ("strips", None),
        ("typing", None),
        ("order", None),
        ("hearing", None),
        ("hearing-list", Some(List::Listeners(1))),
        ("mono", Some(List::Strip(Fader::Input(1)))),
        ("mono-matrix", Some(List::Matrix(Fader::Input(1)))),
        ("matrix", Some(List::Matrix(Fader::Input(2)))),
        ("wide", Some(List::Matrix(Fader::Input(3)))),
        ("adaptive", Some(List::Matrix(Fader::Input(2)))),
        ("everywhere", Some(List::Matrix(Fader::Input(1)))),
        ("surround", Some(List::Matrix(Fader::Input(1)))),
        ("shared", Some(List::Matrix(Fader::Input(2)))),
        ("fewer", Some(List::Channels(Fader::Bus(0)))),
        ("menu", Some(List::Strip(Fader::Bus(1)))),
        ("device", Some(List::Channels(Fader::Bus(0)))),
        ("outputs", Some(List::Channels(Fader::Bus(0)))),
        ("many", Some(List::Channels(Fader::Bus(0)))),
        ("main", Some(List::Main)),
        ("sound", Some(List::Sound)),
        ("settings", Some(List::Settings)),
        ("other-microphone", Some(List::OtherMicrophone)),
        ("output", Some(List::Settings)),
        ("output-lost", Some(List::Settings)),
        ("output-input", Some(List::SystemOutput)),
        ("output-volume", Some(List::VolumeButtons)),
        ("update", Some(List::Settings)),
        ("device-volume", Some(List::Strip(Fader::Bus(0)))),
        ("buffer", Some(List::Sound)),
        ("effects", Some(List::Effects(Strip::Input(1)))),
        ("typing-effects", Some(List::Effects(Strip::Input(1)))),
        ("equalizer", Some(List::Effects(Strip::Input(1)))),
        ("ducking-listens", Some(List::Effects(Strip::Input(1)))),
        ("ducking-acts", Some(List::Effects(Strip::Input(1)))),
        ("analyzer", Some(List::Analyzer(Strip::Input(1)))),
        ("insert-list", Some(List::End(Fader::Return(Strip::Input(1))))),
        ("bus-effects", Some(List::Effects(Strip::Bus(0)))),
        ("plugins", Some(List::Plugins(Fader::Input(2)))),
        ("insert-missing", Some(List::Insert(Strip::Input(1)))),
        ("insert", Some(List::Insert(Strip::Input(1)))),
        ("insert-daw", Some(List::Insert(Strip::Input(1)))),
        ("insert-bus", Some(List::Insert(Strip::Bus(0)))),
        ("analyzer-large", Some(List::Analyzer(Strip::Input(1)))),
        ("effects-large", Some(List::Effects(Strip::Input(1)))),
        ("badges", None),
        ("delay", Some(List::Delay(0))),
        ("delay-wide", Some(List::Delay(1))),
        ("loudness", Some(List::Loudness(Strip::Input(1)))),
        ("loudness-first", Some(List::Loudness(Strip::Input(1)))),
        ("loudness-stopped", Some(List::Loudness(Strip::Input(1)))),
        ("sendspin-code", Some(List::Sendspin(Strip::Input(4)))),
        ("sendspin", Some(List::Sendspin(Strip::Input(4)))),
        ("sendspin-bus", Some(List::Sendspin(Strip::Bus(0)))),
        ("vban-streams", Some(List::Streams(5))),
        ("vban-quiet", Some(List::Streams(4))),
        ("vban-stream", stream.map(List::Stream)),
        ("vban-taken", stream.map(List::Stream)),
        ("vban-sent", Some(List::Sent(1))),
        ("vban-menu", Some(List::Strip(Fader::Bus(1)))),
        ("vban-sources", Some(List::Sources(5))),
        ("recorder-first", Some(List::Virtual)),
        ("recorder-recording", Some(List::Recorder(3))),
        ("recorder-stopped", None),
        ("recorder-settings", Some(List::Recorder(3))),
        ("recorder-wide", Some(List::Recorder(4))),
        ("scenes-first", Some(List::Scenes)),
        ("scenes", Some(List::Scenes)),
        ("scenes-one", Some(List::Scenes)),
        ("presets", Some(List::Presets(Strip::Input(0)))),
        ("split", None),
        ("keys", None),
        ("keys-add", None),
    ] {
        if name == "recorder-first" {
            let added = window.update(&mut cx, |mixer, _, _| {
                for (name, channels, format) in [("Recorder", 2, FileKind::Flac), ("Film", 6, FileKind::Opus)] {
                    let recorder = Recorder { format, quality: format.usual_quality(), folder: None };
                    let bus = Bus { channels, recorder: Some(recorder), ..Bus::new(name.into(), name.into()) };
                    let _ = mixer.session.add_bus(&bus);
                }
                let gone: Vec<_> = mixer.layout.inputs.iter().map(|i| i.index).filter(|i| *i > 1).collect();
                gone.into_iter().for_each(|i| mixer.session.remove_input(i));
            });
            added.map_err(|e| e.to_string())?;
        }
        if name == "scenes" || name == "keys" {
            window.update(&mut cx, |mixer, window, cx| controls(name, mixer, window, cx)).map_err(|e| e.to_string())?;
        }
        let apart = list.is_some_and(|l| l.tab().is_some());
        let resized = window.update(&mut cx, |mixer, _, cx| {
            let room = size(px(1400.), px(760.));
            let large = name.ends_with("-large").then(|| WindowBounds::Windowed(Bounds::new(Point::default(), room)));
            if large != mixer.options_bounds {
                mixer.close_options(cx);
                mixer.options_bounds = large;
            }
        });
        resized.map_err(|e| e.to_string())?;
        cx.run_until_parked();
        // a list is where it belongs by the second frame
        for _ in 0..3 {
            let drawn = window.update(&mut cx, |mixer, window, cx| {
                if !apart && mixer.menu.as_ref().map(|m| m.list) != list {
                    match list {
                        Some(list) => mixer.open_menu(list, window, cx),
                        None => mixer.close_menu(window, cx),
                    }
                }
                if apart && mixer.options.as_ref().map(|m| m.list) != list {
                    list.into_iter().for_each(|list| mixer.open_menu(list, window, cx));
                }
                // devices that this computer doesn't have
                mixer.pretend = match name {
                    "outputs" => Some(8),
                    "many" => Some(32),
                    "fewer" => Some(2),
                    "main" | "sound" | "buffer" | "insert" | "insert-daw" => Some(2),
                    _ => None,
                };
                if let ("buffer", Some(menu)) = (name, &mut mixer.menu) {
                    let _ = mixer.session.set_buffer("decklink", Some(64));
                    menu.device = Some("decklink".into());
                }
                let mix = |input: usize, bus, mix| _ = mixer.session.set_mix(Strip::Input(input), bus, mix);
                match name {
                    "adaptive" => mix(2, 0, Mix::Adaptive),
                    "everywhere" => mix(1, 1, Mix::Everywhere),
                    "surround" => mix(1, 1, Mix::Surround),
                    "shared" => mix(2, 1, Mix::Surround),
                    "mono" | "mono-matrix" => {
                        let _ = mixer.session.set_channels(Strip::Input(1), 1);
                    }
                    "fewer" => {
                        let _ = mixer.session.set_bus_outputs(0, &[]);
                        let _ = mixer.session.set_channels(Strip::Bus(0), 6);
                        mixer.session.set_adaptive(0, true);
                    }
                    "menu" => [(1, 1), (2, 0), (2, 1)].into_iter().for_each(|(i, b)| mix(i, b, Mix::Plain)),
                    _ => {}
                }
                match name {
                    "everywhere" | "surround" | "shared" => mixer.matrix_to = Some(1),
                    "matrix" | "adaptive" => mixer.matrix_to = Some(0),
                    _ => {}
                }
                if name == "insert-daw" {
                    let place = DetourPlace { daw: true, ..Default::default() };
                    let _ = mixer.session.set_detour(Strip::Input(1), place);
                }
                mixer.pretend_paired =
                    if name == "sendspin-code" { None } else { toml::from_str::<Paired>(&paired).ok() };
                if name == "settings" && login::state() == Some(login::State::Off) {
                    login::toggle();
                    mixer.login.found(login::state());
                }
                mixer.pretend_lost = name == "output-lost";
                if name == "output" && mixer.layout.kept_output().is_none() {
                    mixer.keep_at(None);
                }
                if name == "update" && mixer.layout.kept_output().is_some() {
                    let _ = mixer.session.keep_output(None);
                    let added = mixer.session.layout().inputs.last().map(|i| i.index);
                    added.into_iter().for_each(|i| mixer.session.remove_input(i));
                }
                updates::system::pretend((name == "update").then_some("0.14.0"));
                mixer.updates = updates::state();
                mixer.reach = match name {
                    "ducking-listens" => Some(Reach::Listens),
                    "ducking-acts" => Some(Reach::Acts),
                    _ => None,
                };
                (mixer.pretend_quiet, mixer.pretend_taken) = (name == "vban-quiet", name == "vban-taken");
                let what = match name {
                    "loudness" => Measure::Start,
                    _ => Measure::Stop,
                };
                if apart {
                    mixer.session.measure(Strip::Input(1), what);
                }
                mixer.pretend_loudness = name;
                mixer.pretend_recorder = name.strip_prefix("recorder-");
                hearing(name, mixer);
                mixer.update();
                mixer.ends = [-14.0, -20.0];
                if name == "delay" {
                    let _ = mixer.session.set_channels(Strip::Bus(0), 4);
                    let lag = &mixer.controls().buses[0].lag;
                    lag.all.set(40.0);
                    lag.channels[2..4].iter().for_each(|c| c.set(35.0));
                    mixer.session.set_delayed(0, true);
                }
                if name.starts_with("loudness") {
                    let target = (name == "loudness").then_some(-23.0);
                    mixer.controls().inputs[1].loudness.set_target(target);
                }
                if name == "badges" {
                    let (bus, strip) = (&mixer.controls().buses[0], Strip::Bus(0));
                    bus.lag.on.store(true, Relaxed);
                    mixer.set_cell(Fader::Bus(0), End::Bus(1), (0, 1), Cell { on: true, db: -6.0 });
                    mixer.session.measure(strip, Measure::Start);
                    mixer.session.measure(Strip::Input(0), Measure::Start);
                }
                let second = mixer.session.layout().scenes.get(1).map(|s| s.id.clone());
                mixer.scenes.open = second.filter(|_| name == "scenes-one");
                if name == "presets" {
                    mixer.controls().inputs[0].effects.compressor.makeup.set(7.0);
                }
                mixer.keys.pretend(name);
                let typed = match name {
                    "typing" => Some(Value::Fader(Fader::Input(1))),
                    "typing-effects" => Some(Value::Dial(Strip::Input(1), Dial::Threshold)),
                    _ => None,
                };
                match typed.filter(|t| mixer.typed_field(*t).is_none()) {
                    Some(typed) => mixer.type_value(typed, window, cx),
                    None if typed.is_none() => mixer.typing = None,
                    None => {}
                }
                mixer.moving = None;
                if name == "order" {
                    mixer.move_strip(Fader::Input(2), px(400.), px(200.));
                }
                if name == "split" && mixer.layout.inputs.len() < 5 {
                    (0..4).for_each(|_| _ = mixer.session.duplicate_input(1));
                    mixer.width = f32::from(window.viewport_size().width);
                    mixer.move_split(520.0);
                }
                if name == "split" {
                    mixer.sides[0].set_offset(Point::new(px(-230.), px(0.)));
                }
                mixer.reductions[0] = 6.0;
                mixer.gates[0] = 0.0;
                if let Some(source) = mixer.sendspin_source(4) {
                    mixer.controls().sources[source].set_db(-3.7);
                }
                if name == "equalizer" {
                    let e = &mixer.controls().inputs[1].effects.equalizer;
                    [&e.on, &e.cutting, &e.high_cutting].iter().for_each(|on| on.store(true, Relaxed));
                    let gains = [(&e.low_gain, -3.0), (&e.low_mid_gain, -4.0), (&e.mid_gain, 6.0), (&e.high_gain, 3.0)];
                    gains.iter().for_each(|(gain, db)| gain.set(*db));
                    e.mid_q.set(3.0);
                }
                if name == "outputs" {
                    mixer.set_cell(Fader::Bus(0), End::Device, (0, 6), Cell { on: true, db: -6.0 });
                }
                for (i, meters) in mixer.meters.iter_mut().enumerate() {
                    *meters = [-14., -13., -9., -20., -28., -27., -35., -60.].map(|db| db - i as f32 % 5.);
                }
                mixer.history.pretend();
                mixer.spectrum.pretend();
                let shown: Vec<_> = mixer.highest.iter_mut().zip(&mixer.meters).enumerate().collect();
                for (i, (highest, meters)) in shown {
                    highest.pretend(*meters, if i == 1 { 1.2 } else { -5.1 - i as f32 % 5. });
                }
                cx.notify();
            });
            drawn.map_err(|e| e.to_string())?;
            cx.run_until_parked();
        }
        let options = window.update(&mut cx, |mixer, _, _| mixer.options_window).ok().flatten();
        let keys = window.update(&mut cx, |mixer, _, _| mixer.keys.window).ok().flatten();
        let shown = options.filter(|_| apart).or(keys).unwrap_or(window.into());
        let picture = cx.capture_screenshot(shown).map_err(|e| e.to_string())?;
        picture.save(folder.join(format!("{name}.png"))).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Scenes, presets, and what keys and MIDI devices do
fn controls(name: &str, mixer: &mut Mixer, window: &mut Window, cx: &mut Context<Mixer>) {
    let session = mixer.session.clone();
    if name == "scenes" {
        let ids: Vec<_> = ["Break", "Meeting", "Show"].into_iter().filter_map(|n| session.add_scene(n).ok()).collect();
        let order = [&ids[2], &ids[0], &ids[1]];
        let mut config = session.config();
        config.scenes.sort_by_key(|s| order.iter().position(|id| **id == s.id));
        let _ = session.apply(&config, 0.0);
        let _ = session.set_scene(&ids[0], |s| (s.effects, s.fade) = (false, 3.0));
        let midi = |channel, signal| Some(Midi { device: "nanoKONTROL2".into(), channel, signal });
        let key = |k: &str| Some(format!("ctrl-alt-{k}"));
        let inputs = session.layout().inputs.clone();
        let (voice, guitar) = (inputs[0].id.clone(), inputs[1].id.clone());
        let recorder = session.layout().buses.iter().find(|b| b.recorder.is_some()).map(|b| b.id.clone());
        let control = |does, key, midi| Control { does, key, midi };
        session.set_controls(vec![
            control(Does::Mute(voice.clone()), key("m"), midi(1, Signal::Note(36))),
            control(Does::Heard(voice), Some("f13".into()), None),
            control(Does::Level(guitar), None, midi(2, Signal::Control(7))),
            control(Does::Scene(ids[2].clone()), key("1"), None),
            control(Does::Scene(ids[0].clone()), key("2"), midi(1, Signal::Program(1))),
            control(Does::Record(recorder.unwrap_or_default()), None, midi(1, Signal::Note(38))),
        ]);
        session.set_sends_back("nanoKONTROL2", true);
        session.begin();
        session.controls().inputs[1].level.set_db(-7.0);
        session.end(None);
        mixer.presets.pretend(Strip::Input(0), "i1", session.controls());
    } else {
        mixer.start_controls();
        mixer.open_keys(window, cx);
    }
}

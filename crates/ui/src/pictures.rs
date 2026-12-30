//! Draws the window into pictures, without showing it: `cargo run --features pictures -- <folder>`.

use crate::effects::Reach;
use crate::login;
use crate::mixer::{End, Fader, List, Mixer};
use busmix_io::engine::Cell;
use busmix_io::{Config, DetourPlace, Paired, Session, Strip};
use gpui::{AppContext, HeadlessAppContext, px, size};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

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
        ("matrix", Some(List::Matrix(Fader::Input(2)))),
        ("wide", Some(List::Matrix(Fader::Input(3)))),
        ("menu", Some(List::Strip(Fader::Bus(1)))),
        ("device", Some(List::Channels(Fader::Bus(0)))),
        ("outputs", Some(List::Channels(Fader::Bus(0)))),
        ("many", Some(List::Channels(Fader::Bus(0)))),
        ("main", Some(List::Main)),
        ("sound", Some(List::Sound)),
        ("login", Some(List::Login)),
        ("device-volume", Some(List::Strip(Fader::Bus(0)))),
        ("buffer", Some(List::Sound)),
        ("effects", Some(List::Effects(Strip::Input(1)))),
        ("equalizer", Some(List::Effects(Strip::Input(1)))),
        ("ducking-listens", Some(List::Effects(Strip::Input(1)))),
        ("ducking-acts", Some(List::Effects(Strip::Input(1)))),
        ("analyzer", Some(List::Analyzer(Strip::Input(1)))),
        ("bus-effects", Some(List::Effects(Strip::Bus(0)))),
        ("plugins", Some(List::Plugins(Fader::Input(2)))),
        ("insert-missing", Some(List::Insert(Strip::Input(1)))),
        ("insert", Some(List::Insert(Strip::Input(1)))),
        ("insert-daw", Some(List::Insert(Strip::Input(1)))),
        ("insert-bus", Some(List::Insert(Strip::Bus(0)))),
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
    ] {
        // a list is where it belongs by the second frame
        for _ in 0..3 {
            let drawn = window.update(&mut cx, |mixer, window, cx| {
                if mixer.menu.as_ref().map(|m| m.list) != list {
                    match list {
                        Some(list) => mixer.open_menu(list, window, cx),
                        None => mixer.close_menu(window, cx),
                    }
                }
                // devices that this computer doesn't have
                mixer.pretend = match name {
                    "outputs" => Some(8),
                    "many" => Some(32),
                    "main" | "sound" | "buffer" | "insert" | "insert-daw" => Some(2),
                    _ => None,
                };
                if let ("buffer", Some(menu)) = (name, &mut mixer.menu) {
                    let _ = mixer.session.set_buffer("decklink", Some(64));
                    menu.device = Some("decklink".into());
                }
                if name == "insert-daw" {
                    let place = DetourPlace { daw: true, ..Default::default() };
                    let _ = mixer.session.set_detour(Strip::Input(1), place);
                }
                mixer.pretend_paired =
                    if name == "sendspin-code" { None } else { toml::from_str::<Paired>(&paired).ok() };
                if name == "login" && login::state() == Some(login::State::Off) {
                    login::toggle();
                    mixer.login.found(login::state());
                }
                mixer.reach = match name {
                    "ducking-listens" => Some(Reach::Listens),
                    "ducking-acts" => Some(Reach::Acts),
                    _ => None,
                };
                (mixer.pretend_quiet, mixer.pretend_taken) = (name == "vban-quiet", name == "vban-taken");
                mixer.update();
                mixer.ends = [-14.0, -20.0];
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
        let picture = cx.capture_screenshot(window.into()).map_err(|e| e.to_string())?;
        picture.save(folder.join(format!("{name}.png"))).map_err(|e| e.to_string())?;
    }
    Ok(())
}

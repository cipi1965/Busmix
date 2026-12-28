//! Draws the window into pictures, without showing it: `cargo run --features pictures -- <folder>`.

use crate::mixer::{End, Fader, List, Mixer};
use busmix_io::engine::Cell;
use busmix_io::{Config, Session};
use gpui::{AppContext, HeadlessAppContext, px, size};
use std::path::Path;
use std::sync::Arc;

pub fn draw(folder: &Path) -> busmix_io::Result<()> {
    // away from the plugins that this computer's mixer knows; nothing else runs yet
    unsafe { std::env::set_var("BUSMIX_HOME", folder.join("home")) }
    let render = gpui_platform::current_headless_renderer;
    let mut cx = HeadlessAppContext::with_platform(gpui_platform::bench_text_system(), Arc::new(()), render);
    let session = Session::start(&Config::parse(include_str!("../pictures.toml"))?, None)?;
    let window = cx.open_window(size(px(1256.), px(664.)), |window, cx| {
        cx.new(|cx| {
            let mut mixer = Mixer::new(session, None, false, cx);
            mixer.show_in(window, cx);
            mixer
        })
    });
    let window = window.map_err(|e| e.to_string())?;
    for (name, list) in [
        ("strips", None),
        ("matrix", Some(List::Matrix(Fader::Input(2)))),
        ("wide", Some(List::Matrix(Fader::Input(3)))),
        ("menu", Some(List::Strip(Fader::Bus(1)))),
        ("device", Some(List::Channels(Fader::Bus(0)))),
        ("outputs", Some(List::Channels(Fader::Bus(0)))),
        ("many", Some(List::Channels(Fader::Bus(0)))),
        ("plugins", Some(List::Plugins(Fader::Input(2)))),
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
                    _ => None,
                };
                mixer.update();
                if name == "outputs" {
                    mixer.set_cell(Fader::Bus(0), End::Device, (0, 6), Cell { on: true, db: -6.0 });
                }
                for (i, meters) in mixer.meters.iter_mut().enumerate() {
                    *meters = [-14., -13., -9., -20., -28., -27., -35., -60.].map(|db| db - i as f32 % 5.);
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

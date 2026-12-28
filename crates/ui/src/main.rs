//! Prototype of the mixer's window: strips and buses with faders, buttons and live meters.
//!
//!     busmix-ui [<configuration file>] [--seconds <n>]
//!
//! Without a file it shows test tones, with the output muted. With `--seconds` it ends by itself and reports how
//! smoothly it drew and whether the audio had glitches.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod mixer;
mod timing;

use busmix_io::{Config, Session};
use gpui::{App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowKind, WindowOptions, px, size};
use mixer::Mixer;
use std::time::Duration;

const DEMO: &str = include_str!("../demo.toml");

fn main() {
    if let Err(e) = start() {
        eprintln!("busmix-ui: {e}");
        std::process::exit(1);
    }
}

fn start() -> busmix_io::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut seconds = None;
    if let Some(i) = args.iter().position(|a| a == "--seconds") {
        let value = args.get(i + 1).and_then(|s| s.parse::<f32>().ok());
        seconds = Some(value.ok_or("--seconds needs a number")?);
        args.drain(i..i + 2);
    }
    let text = match args.first() {
        Some(file) => std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?,
        None => DEMO.to_owned(),
    };
    let session = Session::start(&Config::parse(&text)?)?;
    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.), px(560.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(1100.), px(560.))),
            titlebar: Some(TitlebarOptions { title: Some("Busmix".into()), ..Default::default() }),
            ..Default::default()
        };
        let options = match seconds {
            None => options,
            // A timed run mustn't take the keyboard from whoever is working. It has to be in front, though, and draw
            // at full speed: covered windows don't draw.
            Some(_) => {
                WindowOptions { focus: false, kind: WindowKind::PopUp, inactive_frame_interval: None, ..options }
            }
        };
        let opened = cx.open_window(options, move |_, cx| cx.new(|_| Mixer::new(session)));
        cx.spawn(async move |cx| {
            let window = match opened.await {
                Ok(window) => window,
                Err(e) => {
                    eprintln!("busmix-ui: {e}");
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            if let Some(seconds) = seconds {
                cx.background_executor().timer(Duration::from_secs_f32(seconds)).await;
                let _ = window.update(cx, |mixer, _, _| mixer.report());
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| cx.quit()).detach();
    });
    Ok(())
}

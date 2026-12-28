//! The mixer's window: inputs and buses with faders, routes and live meters.
//!
//!     busmix-ui [<configuration file> | --demo] [--seconds <n>]
//!
//! Without a file it opens the setup of the last time and saves changes to it. Changes to a file given here aren't
//! saved. The demo plays test tones, with the output muted. With `--seconds` it ends by itself and reports how
//! smoothly it drew and whether the audio had glitches.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod choices;
mod field;
mod look;
mod mixer;
mod strips;
mod timing;

use busmix_io::{Config, Session, files};
use gpui::{
    App, Bounds, Context, KeyBinding, Menu, MenuItem, TitlebarOptions, Window, WindowBounds, WindowKind, WindowOptions,
    actions, div, point, prelude::*, px, rgb, size,
};
use mixer::Mixer;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEMO: &str = include_str!("../demo.toml");
const FIRST: &str = include_str!("../first.toml");

actions!(busmix, [Quit]);

struct Opened {
    session: Session,
    file: Option<PathBuf>,
}

/// Shown instead of the mixer when it can't start: started from the desktop, there's no terminal for it.
struct Problem(String);

impl Render for Problem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let text = div().max_w(px(520.)).child(self.0.clone());
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(look::WINDOW))
            .text_color(rgb(look::TEXT))
            .child(text)
    }
}

fn open(source: Option<&str>) -> busmix_io::Result<Opened> {
    // the demo has no virtual devices, so it can run beside a mixer
    let only = (source != Some("--demo")).then(files::only_one).transpose()?;
    let read = |file: &Path| std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()));
    let (text, name, file) = match source {
        Some("--demo") => (DEMO.to_owned(), PathBuf::new(), None),
        Some(file) => (read(Path::new(file))?, file.into(), None),
        None => {
            let file = files::folder()?.join(files::SETUP);
            let text = if file.exists() { read(&file)? } else { FIRST.to_owned() };
            (text, file.clone(), Some(file))
        }
    };
    let config = Config::parse(&text).map_err(|e| format!("{}: {e}", name.display()))?;
    Ok(Opened { session: Session::start(&config, only)?, file })
}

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
    let opened = open(args.first().map(String::as_str));
    if let Err(e) = &opened {
        eprintln!("busmix-ui: {e}");
    }
    gpui_platform::application().run(move |cx: &mut App| {
        cx.on_action(|_: &Quit, cx| cx.quit());
        let quit = if cfg!(target_os = "macos") { "cmd-q" } else { "ctrl-q" };
        cx.bind_keys([KeyBinding::new(quit, Quit, None)]);
        cx.set_menus([Menu::new("Busmix").items([MenuItem::action("Quit Busmix", Quit)])]);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(1256.), px(664.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(700.), px(664.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Busmix".into()),
                appears_transparent: cfg!(target_os = "macos"),
                traffic_light_position: Some(point(px(14.), px(14.))),
            }),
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
        let Opened { session, file } = match opened {
            Ok(opened) => opened,
            Err(e) => {
                cx.open_window(options, |_, cx| cx.new(|_| Problem(e))).detach();
                cx.activate(true);
                return;
            }
        };
        if seconds.is_none() {
            cx.activate(true);
        }
        let opened = cx.open_window(options, move |window, cx| {
            let mixer = cx.new(|cx| Mixer::new(session, file, seconds.is_some(), window, cx));
            window.focus(&mixer.read(cx).focus.clone(), cx);
            mixer
        });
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
    });
    Ok(())
}

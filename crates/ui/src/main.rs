//! The mixer's window: inputs and buses with faders, routes and live meters.
//!
//!     busmix-ui [<configuration file> | --demo] [--seconds <n>] [--background | --login]
//!
//! Without a file it opens the setup of the last time and saves changes to it. Changes to a file given here aren't
//! saved. The demo plays test tones, with the output muted. With `--seconds` it ends by itself and reports how
//! smoothly it drew and whether the audio had glitches.
//!
//! It has an icon in the Mac's menu bar or Windows' tray, and can stay there when the window is closed. With
//! `--background` it starts there, without a window. `--login` is how the system starts it:
//! then a setting says whether there's a window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod analyzer;
mod channels;
mod choices;
mod detour;
mod effects;
mod field;
mod hotkeys;
mod keys;
mod lag;
mod login;
mod look;
mod loudness;
mod menubar;
mod mixer;
mod options;
#[cfg(feature = "pictures")]
mod pictures;
mod plugins;
mod presets;
mod recorder;
mod remote;
mod scenes;
mod sendspin;
mod settings;
mod steps;
mod strips;
mod timing;
mod tray;
mod updates;
mod vban;

use busmix_io::{Config, Session, files};
use gpui::{
    ActivationPolicy, App, Bounds, Context, Entity, Global, KeyBinding, Menu, MenuItem, QuitMode, TitlebarOptions,
    Window, WindowBounds, WindowHandle, WindowId, WindowKind, WindowOptions, WindowingRequest, actions, div, point,
    prelude::*, px, rgb, size,
};
use mixer::Mixer;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEMO: &str = include_str!("../demo.toml");
const FIRST: &str = include_str!("../first.toml");

actions!(busmix, [Quit, Close, Undo, Redo]);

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
    #[cfg(feature = "pictures")]
    let start = || pictures::draw(Path::new(&std::env::args().nth(1).ok_or("which folder?")?));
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
    let mut given = |name: &str| args.iter().position(|a| a == name).map(|i| args.remove(i)).is_some();
    let (mut background, at_login) = (given("--background"), given("--login"));
    let opened = open(args.first().map(String::as_str));
    #[cfg(windows)]
    if opened.is_err() && args.is_empty() && tray::show_running(!background && !at_login) {
        return Ok(());
    }
    if let Err(e) = &opened {
        eprintln!("busmix-ui: {e}");
    }
    // it ends when `window_closed` says so
    let application = gpui_platform::application().with_quit_mode(QuitMode::Explicit);
    let works = seconds.is_none() && args.first().is_none_or(|a| a != "--demo");
    let stays = seconds.is_none() && opened.is_ok();
    // in the Dock only once it has a window
    let application = if stays && cfg!(target_os = "macos") {
        application.with_windowing(WindowingRequest::Headless)
    } else {
        application
    };
    // the app was opened again, or its Dock icon was clicked
    application.on_reopen(show);
    application.run(move |cx: &mut App| {
        // also when the system ends it, as it does to log out
        cx.on_app_quit(|cx| {
            if let Some(running) = cx.try_global::<Running>() {
                running.mixer.read(cx).session.end_recordings();
            }
            async {}
        })
        .detach();
        cx.on_action(|_: &Quit, cx| quit(cx));
        cx.on_action(|_: &Close, cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        let (quit_key, close_key) = if cfg!(target_os = "macos") { ("cmd-q", "cmd-w") } else { ("ctrl-q", "ctrl-w") };
        cx.bind_keys([KeyBinding::new(quit_key, Quit, None), KeyBinding::new(close_key, Close, None)]);
        cx.bind_keys(step_keys());
        cx.set_menus([
            Menu::new("Busmix").items([MenuItem::action("Close Window", Close), MenuItem::action("Quit Busmix", Quit)]),
            Menu::new("Edit").items([MenuItem::action("Undo", Undo), MenuItem::action("Redo", Redo)]),
        ]);
        cx.on_window_closed(|cx, id| window_closed(id, cx)).detach();
        let Opened { session, file } = match opened {
            Ok(opened) => opened,
            Err(e) => {
                cx.open_window(options(None, false, cx), |_, cx| cx.new(|_| Problem(e))).detach();
                cx.activate(true);
                return;
            }
        };
        let mixer = cx.new(|cx| Mixer::new(session, file, seconds.is_some(), cx));
        // the demo and a timed run may be beside the mixer that has them
        if works {
            mixer.update(cx, |mixer, _| mixer.start_controls());
        }
        cx.set_global(Running { icon: None, mixer, stays, timed: seconds.is_some(), opening: false, window: None });
        #[cfg(target_os = "macos")]
        let at_login = at_login || stays && login::started_it();
        background |= at_login && !cx.global::<Running>().mixer.read(cx).login.choices.login_shows;
        if stays {
            #[cfg(not(any(test, feature = "pictures")))]
            updates::start();
            add_icon(cx);
        }
        if !background || !cx.global::<Running>().stays {
            show(cx);
        }
        if let Some(seconds) = seconds {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_secs_f32(seconds)).await;
                cx.update(|cx| {
                    if let Some(running) = cx.try_global::<Running>() {
                        running.mixer.read(cx).report();
                    }
                    quit(cx);
                });
            })
            .detach();
        }
    });
    Ok(())
}

fn step_keys() -> Vec<KeyBinding> {
    if cfg!(target_os = "macos") {
        return vec![KeyBinding::new("cmd-z", Undo, None), KeyBinding::new("cmd-shift-z", Redo, None)];
    }
    let redo = ["ctrl-y", "ctrl-shift-z"].map(|key| KeyBinding::new(key, Redo, None));
    redo.into_iter().chain([KeyBinding::new("ctrl-z", Undo, None)]).collect()
}

/// The mixer, which has a window or not.
struct Running {
    /// Goes before the mixer, whose devices close when nothing holds it any more
    icon: Option<Icon>,
    mixer: Entity<Mixer>,
    /// It has an icon, so it can go on without a window
    stays: bool,
    timed: bool,
    /// The window is on its way
    opening: bool,
    window: Option<WindowHandle<Mixer>>,
}
impl Global for Running {}

fn options(last: Option<WindowBounds>, timed: bool, cx: &App) -> WindowOptions {
    let bounds = || WindowBounds::Windowed(Bounds::centered(None, size(px(1256.), px(664.)), cx));
    let options = WindowOptions {
        window_bounds: Some(last.unwrap_or_else(bounds)),
        window_min_size: Some(size(px(800.), px(664.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Busmix".into()),
            appears_transparent: cfg!(target_os = "macos"),
            traffic_light_position: Some(point(px(14.), px(14.))),
        }),
        ..Default::default()
    };
    if !timed {
        return options;
    }
    // A timed run mustn't take the keyboard from whoever is working. It has to be in front, though, and draw at full
    // speed: covered windows don't draw.
    WindowOptions { focus: false, kind: WindowKind::PopUp, inactive_frame_interval: None, ..options }
}

/// Opens the window, or brings it to the front.
fn show(cx: &mut App) {
    if !cx.has_global::<Running>() {
        return;
    }
    let running = cx.global_mut::<Running>();
    let (mixer, timed, window) = (running.mixer.clone(), running.timed, running.window);
    if let Some(window) = window
        && window.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        cx.activate(true);
        return;
    }
    if std::mem::replace(&mut cx.global_mut::<Running>().opening, true) {
        return;
    }
    if !timed {
        cx.set_activation_policy(ActivationPolicy::Regular);
        cx.activate(true);
    }
    let options = options(mixer.read(cx).bounds, timed, cx);
    let opened = cx.open_window(options, move |window, cx| {
        mixer.update(cx, |mixer, cx| mixer.show_in(window, cx));
        mixer
    });
    cx.spawn(async move |cx| {
        let opened = opened.await;
        cx.update(|cx| {
            if !cx.has_global::<Running>() {
                return;
            }
            let running = cx.global_mut::<Running>();
            running.opening = false;
            match opened {
                Ok(window) => running.window = Some(window),
                Err(e) => {
                    eprintln!("busmix-ui: {e}");
                    if !running.stays {
                        quit(cx);
                    }
                }
            }
        });
    })
    .detach();
}

/// Goes on without the window, or ends. That with a strip's options closes with it, and changes nothing by itself.
fn window_closed(closed: WindowId, cx: &mut App) {
    if let Some(running) = cx.try_global::<Running>() {
        if running.window.is_none_or(|w| w.window_id() != closed) {
            return;
        }
        let mixer = running.mixer.clone();
        cx.global_mut::<Running>().window = None;
        mixer.update(cx, |mixer, cx| {
            mixer.close_options(cx);
            mixer.close_keys(cx);
        });
        if !cx.global::<Running>().stays || !mixer.read(cx).login.choices.close_hides {
            quit(cx);
            return;
        }
    } else {
        if cx.windows().is_empty() {
            quit(cx);
        }
        return;
    }
    cx.set_activation_policy(ActivationPolicy::Accessory);
}

/// Saves, and lets go of the mixer so that it closes its devices.
fn quit(cx: &mut App) {
    if cx.has_global::<Running>() {
        let running = cx.remove_global::<Running>();
        running.mixer.update(cx, |mixer, _| {
            mixer.stop_controls();
            mixer.save();
            // others may still have the session
            mixer.session.end_recordings();
        });
    }
    #[cfg(all(windows, not(any(test, feature = "pictures"))))]
    updates::stop();
    cx.quit();
}

#[cfg(target_os = "macos")]
use menubar::MenuBar as Icon;
#[cfg(windows)]
use tray::Tray as Icon;

/// The one in the menu bar or the tray
fn add_icon(cx: &mut App) {
    let later = |what: fn(&mut App)| {
        let cx = cx.to_async();
        move || cx.spawn(async move |cx| cx.update(what)).detach()
    };
    let session = cx.global::<Running>().mixer.read(cx).session.clone();
    let icon = Icon::new(session, later(show), later(quit));
    let running = cx.global_mut::<Running>();
    if icon.is_none() {
        eprintln!("busmix-ui: there's no place for the icon");
        running.stays = false;
        return;
    }
    running.icon = icon;
    cx.spawn(async move |cx| {
        let update = |cx: &mut App| cx.try_global::<Running>().map(|r| r.icon.iter().for_each(Icon::update)).is_some();
        while cx.update(update) {
            cx.background_executor().timer(Duration::from_secs(1)).await;
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::sync::Arc;

    const SETUP: &str = r#"
        input = [{ id = "i", name = "Tone", source = [{ from = { tone = 440.0 } }] }]
        bus = [{ id = "b", name = "Speakers", device = "nothing" }]
    "#;

    fn run(stays: bool, file: Option<PathBuf>, cx: &mut TestAppContext) {
        cx.update(|cx| {
            let session = Session::start(&Config::parse(SETUP).unwrap(), None).unwrap();
            let mixer = cx.new(|cx| Mixer::new(session, file, false, cx));
            cx.on_window_closed(|cx, id| window_closed(id, cx)).detach();
            cx.set_global(Running { icon: None, mixer, stays, timed: false, opening: false, window: None });
            // asked for twice, it's still one
            show(cx);
            show(cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
    }
    fn close(cx: &mut TestAppContext) {
        let window = cx.update(|cx| cx.global::<Running>().window.unwrap());
        window.update(cx, |_, window, _| window.remove_window()).unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 0);
    }

    #[gpui::test]
    fn the_mixer_goes_on_without_its_window(cx: &mut TestAppContext) {
        // on Windows it's not what the close button does at first
        let folder = std::env::temp_dir().join(format!("busmix-hides-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("window.toml"), "close_hides = true").unwrap();
        run(true, Some(folder.join(files::SETUP)), cx);
        let session = cx.update(|cx| cx.global::<Running>().mixer.read(cx).session.clone());
        session.rename_input(0, "Guitar").unwrap();
        close(cx);
        session.rename_bus(0, "Headphones").unwrap();
        cx.update(show);
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        let layout = cx.update(|cx| cx.global::<Running>().mixer.read(cx).session.layout());
        assert_eq!((&*layout.inputs[0].name, &*layout.buses[0].name), ("Guitar", "Headphones"));
        // the options go with the mixer's window, and nothing else happens when they're closed alone
        let options = |cx: &mut TestAppContext| {
            let window = cx.update(|cx| cx.global::<Running>().window.unwrap());
            let open = |m: &mut Mixer, window: &mut Window, cx: &mut Context<Mixer>| {
                m.open_options(mixer::List::Effects(busmix_io::Strip::Input(0)), window, cx);
            };
            window.update(cx, open).unwrap();
            cx.run_until_parked();
            assert_eq!(cx.windows().len(), 2);
            cx.update(|cx| cx.global::<Running>().mixer.read(cx).options_window.unwrap())
        };
        let window = options(cx);
        window.update(cx, |_, window, _| window.remove_window()).unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        options(cx);
        close(cx);
        // on a busy computer it takes a while
        for _ in 0..50 {
            if !mixer::problems(&session).is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(mixer::problems(&session), ["Headphones: not connected"]);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[gpui::test]
    fn closing_can_end_it_though_it_has_an_icon(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("busmix-quits-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("window.toml"), "close_hides = false").unwrap();
        run(true, Some(folder.join(files::SETUP)), cx);
        close(cx);
        assert!(cx.update(|cx| !cx.has_global::<Running>()));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[gpui::test]
    fn otherwise_closing_saves_and_ends_it(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("busmix-close-{}", std::process::id()));
        let file = folder.join(files::SETUP);
        run(false, Some(file.clone()), cx);
        let session = cx.update(|cx| Arc::downgrade(&cx.global::<Running>().mixer.read(cx).session));
        session.upgrade().unwrap().rename_input(0, "Last change").unwrap();
        close(cx);
        assert!(cx.update(|cx| !cx.has_global::<Running>()));
        // the devices are closed only when nothing holds it
        assert!(session.upgrade().is_none());
        assert!(std::fs::read_to_string(&file).unwrap().contains("Last change"));
        std::fs::remove_dir_all(folder).unwrap();
    }
}

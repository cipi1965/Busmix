//! The window: what it knows and does. How it looks is in `strips`.

use crate::choices::Act;
use crate::effects::{Band, Dial, Shown};
use crate::field::{Ended, Field};
use crate::timing::Timing;
use busmix_io::engine::{BUSES, Controls, INPUTS, Level};
use busmix_io::{
    App, Bus, Config, Device, From, Goes, Input, Layout, Session, SlotStatus, Source, SourcePlace, Status, files,
    new_id, platform,
};
use gpui::{
    AppContext, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, MouseMoveEvent, Pixels, Point, Window,
    WindowBounds, px,
};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

/// How fast meters fall, in dB per second
const FALL: f32 = 26.0;

/// Something with a level, by its place in [`Controls`].
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fader {
    Input(usize),
    Bus(usize),
    Source(usize),
}

impl Fader {
    pub fn level(self, controls: &Controls) -> &Level {
        match self {
            Fader::Input(i) => &controls.inputs[i].level,
            Fader::Bus(b) => &controls.buses[b].level,
            Fader::Source(s) => &controls.sources[s],
        }
    }
    /// For element IDs
    pub fn key(self) -> String {
        match self {
            Fader::Input(i) => format!("input-{i}"),
            Fader::Bus(b) => format!("bus-{b}"),
            Fader::Source(s) => format!("source-{s}"),
        }
    }
}

/// What the mouse has hold of.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Held {
    Fader(Fader),
    /// A setting of an input's effects
    Dial(usize, Dial),
    /// A point of an input's equalizer
    Point(usize, Band),
}

pub struct Drag {
    held: Held,
    from: Point<Pixels>,
    /// Its position when it was taken, 0 to 1: sideways and up
    position: [f32; 2],
    /// How far it goes, sideways and up
    path: [f32; 2],
}

/// A list that can be open.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum List {
    Strip(Fader),
    Sources(usize),
    /// Of a physical bus, or for a new one
    Outputs(Option<usize>),
    /// Buffer and sample rate
    Sound,
    /// Not a list, but it opens and closes like one
    Effects(usize),
}

pub struct Menu {
    pub list: List,
    /// None until they're known
    pub found: Option<(Vec<Device>, Vec<App>)>,
    pub focus: FocusHandle,
    /// What had the keyboard before
    before: Option<FocusHandle>,
}

pub struct Mixer {
    pub session: Rc<Session>,
    pub layout: Layout,
    pub status: Status,
    pub menu: Option<Menu>,
    /// What's getting another name
    pub renaming: Option<(Fader, Entity<Field>)>,
    /// An input that was just added: its first source names it
    fresh: Option<usize>,
    pub focus: FocusHandle,
    /// The file the setup is kept in, if it is
    pub file: Option<PathBuf>,
    saved: Config,
    pub save_problem: Option<String>,
    /// Why the last thing didn't work
    pub problem: Option<String>,
    /// Shown on each meter, in dB
    meters: Vec<[f32; 2]>,
    pub drag: Option<Drag>,
    /// The levels in the open effects panel
    pub shown: Shown,
    /// The band whose numbers are marked there
    pub band: Band,
    /// Scrolled so far, less than a step
    pub scrolled: f32,
    timing: Timing,
    /// Where its window is, or was
    pub bounds: Option<WindowBounds>,
}

/// Where a level is on the fader, 0 to 1. Most of the path is for the levels used most.
pub fn position(db: f32) -> f32 {
    let x = ((db - Level::MIN_DB) / (Level::MAX_DB - Level::MIN_DB)).clamp(0.0, 1.0);
    x.powf(1.6)
}
fn decibels(position: f32) -> f32 {
    Level::MIN_DB + position.clamp(0.0, 1.0).powf(1.0 / 1.6) * (Level::MAX_DB - Level::MIN_DB)
}

/// An app that isn't open is nothing to worry about.
pub fn is_waiting(slot: &SlotStatus) -> bool {
    slot.problem.as_ref().is_some_and(|p| p.starts_with("not running"))
}

/// What isn't working, such as "Headphones: not connected".
#[cfg_attr(not(target_os = "macos"), allow(dead_code, reason = "for the menu bar"))]
pub fn problems(session: &Session) -> Vec<String> {
    let (layout, status) = (session.layout(), session.status());
    let inputs = layout.inputs.iter().flat_map(|i| i.sources.iter().map(|s| (&i.name, &status.sources[s.index])));
    let buses = layout.buses.iter().map(|b| (&b.name, &status.buses[b.index]));
    let wrong = inputs.chain(buses).filter(|(_, slot)| !is_waiting(slot));
    wrong.filter_map(|(name, slot)| slot.problem.as_ref().map(|p| format!("{name}: {p}"))).collect()
}

impl Mixer {
    /// Changes are saved to `file`. With `timed`, `report` can tell how it went.
    pub fn new(session: Session, file: Option<PathBuf>, timed: bool, cx: &mut Context<Self>) -> Self {
        if file.is_some() {
            cx.on_app_quit(|this, _| {
                this.save();
                async {}
            })
            .detach();
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |this, _| this.save()).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        Self {
            layout: session.layout(),
            status: session.status(),
            // a file from an older version is saved again in today's form
            saved: Config::default(),
            session: Rc::new(session),
            menu: None,
            renaming: None,
            fresh: None,
            focus: cx.focus_handle(),
            file,
            save_problem: None,
            problem: None,
            meters: vec![[Level::MIN_DB; 2]; INPUTS + BUSES],
            drag: None,
            shown: Shown::default(),
            band: Band::Mid,
            scrolled: 0.0,
            timing: Timing::new(timed),
            bounds: None,
        }
    }

    /// Shows it in a new window. The one before is closed.
    pub fn show_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.menu, self.renaming, self.fresh, self.drag, self.problem) = (None, None, None, None, None);
        // what had the keyboard is gone, such as a removed bus: keys must still work
        cx.on_focus_lost(window, |this, window, cx| {
            let focus = this.menu.as_ref().map_or(&this.focus, |m| &m.focus).clone();
            window.focus(&focus, cx);
        })
        .detach();
        cx.observe_window_bounds(window, |this, window, _| this.bounds = Some(window.window_bounds())).detach();
        window.focus(&self.focus, cx);
    }

    pub fn controls(&self) -> &Arc<Controls> {
        self.session.controls()
    }

    pub fn save(&mut self) {
        let Some(file) = &self.file else { return };
        let config = self.session.config();
        // after a problem, try until it works
        if config == self.saved && self.save_problem.is_none() {
            return;
        }
        let text = toml::to_string(&config).map_err(|e| e.to_string());
        self.save_problem = text.and_then(|t| files::write(file, &t)).err();
        if self.save_problem.is_none() {
            self.saved = config;
        }
    }

    pub fn open_menu(&mut self, list: List, window: &mut Window, cx: &mut Context<Self>) {
        let (focus, before) = (cx.focus_handle(), window.focused(cx));
        window.focus(&focus, cx);
        self.menu = Some(Menu { list, found: None, focus, before });
        self.problem = None;
        if list == List::Sound {
            cx.notify();
            return;
        }
        if let List::Effects(input) = list {
            self.shown = Shown::default();
            self.shown.update(&self.session.controls().inputs[input].effects, 0.0);
            cx.notify();
            return;
        }
        let find = cx
            .background_executor()
            .spawn(async { (platform::devices().unwrap_or_default(), platform::apps().unwrap_or_default()) });
        cx.spawn(async move |this, cx| {
            let found = find.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(menu) = this.menu.as_mut().filter(|m| m.list == list) {
                    menu.found = Some(found);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fresh = None;
        if let Some(menu) = self.menu.take() {
            window.focus(menu.before.as_ref().unwrap_or(&self.focus), cx);
            cx.notify();
        }
    }

    pub fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let menu = self.menu.is_some();
        match e.keystroke.key.as_str() {
            "tab" if e.keystroke.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            "down" if menu => window.focus_next(cx),
            "up" if menu => window.focus_prev(cx),
            "escape" if menu => self.close_menu(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn rename(&mut self, fader: Fader, window: &mut Window, cx: &mut Context<Self>) {
        let layout = self.session.layout();
        let name = match fader {
            Fader::Input(i) => layout.input(i).map(|i| i.name.clone()),
            Fader::Bus(b) => layout.bus(b).map(|b| b.name.clone()),
            Fader::Source(_) => None,
        };
        let Some(name) = name else { return };
        let field = cx.new(|cx| Field::new(&name, window, cx));
        cx.subscribe_in(&field, window, move |this, field, ended, window, cx| {
            if let Ended::With(new) = ended
                // left empty, it keeps the old name
                && !new.is_empty()
            {
                this.problem = match fader {
                    Fader::Input(i) => this.session.rename_input(i, new),
                    Fader::Bus(b) => this.session.rename_bus(b, new),
                    Fader::Source(_) => Ok(()),
                }
                .err();
            }
            // another one may have been started by the click that ended this one
            if this.renaming.as_ref().is_some_and(|(_, now)| now == field) {
                this.renaming = None;
                if this.menu.is_none() {
                    window.focus(&this.focus.clone(), cx);
                }
            }
            cx.notify();
        })
        .detach();
        self.renaming = Some((fader, field));
        cx.notify();
    }

    /// What a source is called: by the system, or as the setup names it.
    pub fn label(&self, source: &SourcePlace) -> String {
        let name = &self.status.sources[source.index].name;
        match &source.from {
            // the status is from a moment ago, when this place may have had another source
            From::Output => "Output in apps".into(),
            _ if !name.is_empty() => name.clone(),
            From::App(name) | From::Device(name) => name.clone(),
            From::Tone(hz) => format!("{hz} Hz tone"),
        }
    }

    fn buses(&self, physical: bool) -> impl Iterator<Item = usize> {
        let is = move |g: &Goes| matches!(g, Goes::Device(_)) == physical;
        self.layout.buses.iter().filter(move |b| is(&b.goes)).map(|b| b.index)
    }

    pub fn add_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.session.layout().free_name("Input");
        let input = Input::new(new_id(), name);
        match self.session.add_input(&input) {
            Ok(index) => {
                self.open_menu(List::Sources(index), window, cx);
                self.fresh = Some(index);
            }
            Err(e) => self.problem = Some(e),
        }
        cx.notify();
    }

    fn add_bus(&mut self, name: &str, device: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.session.layout().free_name(&name.chars().take(60).collect::<String>());
        let microphone = device.is_none();
        let bus = Bus { id: new_id(), name, device, microphone, gain: 0.0, mute: false, to: vec![] };
        match self.session.add_bus(&bus) {
            Ok(index) => self.rename(Fader::Bus(index), window, cx),
            Err(e) => self.problem = Some(e),
        }
        cx.notify();
    }
    pub fn add_virtual_bus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_bus("Virtual bus", None, window, cx);
    }

    fn toggle_source(&mut self, input: usize, from: From, text: &str) -> busmix_io::Result<()> {
        let layout = self.session.layout();
        let place = layout.input(input).ok_or("the input is gone")?;
        if let Some(there) = place.sources.iter().find(|s| s.from == from) {
            self.session.remove_source(there.index);
            return Ok(());
        }
        let (first, output) = (place.sources.is_empty(), from == From::Output);
        let device = matches!(from, From::Device(_));
        self.session.add_source(input, &Source::new(from))?;
        let strip = &self.controls().inputs[input];
        // Something new must go somewhere to be of use: a captured application would only fall silent. Microphones go
        // to calls, as playing them on speakers would howl.
        if first && !layout.buses.iter().any(|b| strip.routed(b.index)) {
            self.buses(!device).take(1).for_each(|b| strip.route(b, true));
        }
        if first && !output && self.fresh == Some(input) {
            let name: String = text.chars().take(60).collect();
            self.session.rename_input(input, &layout.free_name(&name))?;
        }
        Ok(())
    }

    /// Does what was chosen in the open list.
    pub fn act(&mut self, act: Act, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = self.menu.as_ref().map(|m| m.list) else { return };
        if let (Act::Source(from), List::Sources(input)) = (&act, list) {
            // several can be chosen, so the list stays open
            self.problem = self.toggle_source(input, from.clone(), text).err();
            cx.notify();
            return;
        }
        if let Act::Sound(sound) = act {
            // to try several while listening
            self.problem = self.session.set_sound(sound).err();
            cx.notify();
            return;
        }
        self.close_menu(window, cx);
        let result = match (act, list) {
            (Act::Device(Some(bus), device), _) => {
                self.session.set_goes(bus, Goes::Device(device));
                Ok(())
            }
            (Act::Device(None, device), _) => {
                let name = if device == "default" { "Speakers" } else { text };
                self.add_bus(name, Some(device), window, cx);
                return;
            }
            (Act::Rename, List::Strip(fader)) => {
                self.rename(fader, window, cx);
                Ok(())
            }
            (Act::Microphone(microphone), List::Strip(Fader::Bus(b))) => {
                self.session.set_goes(b, Goes::Virtual { microphone });
                Ok(())
            }
            (Act::Direct(source, on), _) => {
                self.session.set_direct(source, on);
                Ok(())
            }
            (Act::Duplicate, List::Strip(Fader::Input(i))) => self.session.duplicate_input(i).map(drop),
            (Act::Duplicate, List::Strip(Fader::Bus(b))) => self.session.duplicate_bus(b).map(drop),
            (Act::Remove, List::Strip(Fader::Input(i))) => {
                self.session.remove_input(i);
                Ok(())
            }
            (Act::Remove, List::Strip(Fader::Bus(b))) => {
                self.session.remove_bus(b);
                Ok(())
            }
            _ => Ok(()),
        };
        self.problem = result.err();
        cx.notify();
    }

    /// Reads the audio side.
    pub fn update(&mut self) {
        let fall = self.timing.frame().as_secs_f32() * FALL;
        self.status = self.session.status();
        self.layout = self.session.layout();
        if let Some(List::Effects(input)) = self.menu.as_ref().map(|m| m.list) {
            self.shown.update(&self.session.controls().inputs[input].effects, fall);
        }
        let controls = self.session.controls();
        let levels = controls.inputs.iter().map(|s| &s.level).chain(controls.buses.iter().map(|b| &b.level));
        for (shown, level) in self.meters.iter_mut().zip(levels) {
            for (shown, peak) in shown.iter_mut().zip(level.take_peaks()) {
                *shown = (20.0 * peak.log10()).max(*shown - fall).clamp(Level::MIN_DB, Level::MAX_DB);
            }
        }
    }
    pub fn meter(&self, fader: Fader) -> [f32; 2] {
        match fader {
            Fader::Input(i) => self.meters[i],
            Fader::Bus(b) => self.meters[INPUTS + b],
            Fader::Source(_) => [Level::MIN_DB; 2],
        }
    }

    pub fn report(&self) {
        let slots = || self.status.sources.iter().chain(&self.status.buses);
        println!("{}", self.timing.report());
        println!("audio glitches: {}", slots().map(|s| s.glitches).sum::<u64>());
    }

    pub fn nudge(&mut self, fader: Fader, by: f32, cx: &mut Context<Self>) {
        let level = fader.level(self.controls());
        level.set_db(level.db() + by);
        cx.notify();
    }

    pub fn take(&mut self, fader: Fader, from: Point<Pixels>, clicks: usize, path: f32, up: bool) {
        let level = fader.level(self.controls());
        if clicks == 2 {
            level.set_db(0.0);
            self.drag = None;
        } else {
            let position = position(level.db());
            let path = if up { [f32::INFINITY, path] } else { [path, f32::INFINITY] };
            self.drag = Some(Drag { held: Held::Fader(fader), from, position: [position; 2], path });
        }
    }

    pub fn hold(&mut self, held: Held, from: Point<Pixels>, position: [f32; 2], path: [f32; 2]) {
        self.drag = Some(Drag { held, from, position, path });
    }

    pub fn drag_to(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let across = drag.position[0] + (e.position.x - drag.from.x) / px(drag.path[0]);
        let up = drag.position[1] + (drag.from.y - e.position.y) / px(drag.path[1]);
        match drag.held {
            Held::Fader(fader) => {
                // the other one doesn't move
                let position = if drag.path[0].is_finite() { across } else { up };
                fader.level(self.controls()).set_db(decibels(position));
            }
            Held::Dial(input, dial) => dial.set_position(&self.controls().inputs[input].effects, across),
            Held::Point(input, band) => band.move_to(&self.controls().inputs[input].effects, across, up),
        }
        cx.notify();
    }

    pub fn toggle(&mut self, fader: Fader, cx: &mut Context<Self>) {
        fader.level(self.controls()).mute.fetch_xor(true, Relaxed);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, point, size};

    /// Buses that need no device: `a` and `b` are virtual, and `out`'s device doesn't exist.
    const SETUP: &str = r#"
        input = [{ id = "tone", name = "Tone", to = ["a"], source = [{ from = { tone = 440.0 } }] }]
        [[bus]]
        id = "out"
        name = "Out"
        device = "nothing"
        [[bus]]
        id = "a"
        name = "First"
        [[bus]]
        id = "b"
        name = "Second"
    "#;

    fn open(file: Option<PathBuf>, cx: &mut TestAppContext) -> (Entity<Mixer>, &mut VisualTestContext) {
        let session = Session::start(&Config::parse(SETUP).unwrap(), None).unwrap();
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut mixer = Mixer::new(session, file, false, cx);
            mixer.show_in(window, cx);
            mixer
        });
        cx.simulate_resize(size(px(1500.), px(720.)));
        // only an active window tells when something loses the keyboard
        cx.update(|window, _| window.activate_window());
        (view, cx)
    }
    fn click(cx: &mut VisualTestContext, name: &'static str) {
        cx.run_until_parked();
        let bounds = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
    fn read<T>(view: &Entity<Mixer>, cx: &mut VisualTestContext, f: impl FnOnce(&Mixer) -> T) -> T {
        view.read_with(cx, |m, _| f(m))
    }
    fn config(view: &Entity<Mixer>, cx: &mut VisualTestContext) -> Config {
        read(view, cx, |m| m.session.config())
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn buttons_reach_the_engine(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        click(cx, "route-input-0-1");
        click(cx, "route-input-0-2");
        assert_eq!(config(&view, cx).inputs[0].to, ["b"]);
        click(cx, "mute-input-0");
        click(cx, "solo-input-0");
        click(cx, "mute-bus-1");
        let now = config(&view, cx);
        assert!(now.inputs[0].mute && now.inputs[0].solo && now.buses[1].mute && !now.buses[0].mute);
        click(cx, "mute-input-0");
        assert!(!config(&view, cx).inputs[0].mute);
        // buses to buses, both kinds, but never in a circle
        click(cx, "route-bus-0-1");
        click(cx, "route-bus-1-2");
        click(cx, "route-bus-2-0");
        click(cx, "route-bus-2-1");
        let to: Vec<_> = config(&view, cx).buses.into_iter().map(|b| b.to).collect();
        assert_eq!(to, [vec!["a".to_owned()], vec!["b".into()], vec![]]);
        assert!(cx.debug_bounds("route-bus-1-1").is_none(), "a bus can't go to itself");
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn faders_follow_the_mouse(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        cx.run_until_parked();
        let from = cx.debug_bounds("fader-input-0").unwrap().center();
        let db = |cx: &mut VisualTestContext| read(&view, cx, |m| m.controls().inputs[0].level.db());
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        // out of the fader sideways: it stays taken
        cx.simulate_mouse_move(point(from.x + px(200.), from.y + px(50.)), MouseButton::Left, Modifiers::none());
        assert!((-25.0..-8.0).contains(&db(cx)));
        cx.simulate_mouse_move(point(from.x, from.y + px(900.)), MouseButton::Left, Modifiers::none());
        assert_eq!(db(cx), Level::MIN_DB);
        cx.simulate_mouse_move(point(from.x, from.y - px(900.)), MouseButton::Left, Modifiers::none());
        assert!((db(cx) - Level::MAX_DB).abs() < 0.01);
        cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(from, None, Modifiers::none());
        assert!((db(cx) - Level::MAX_DB).abs() < 0.01, "released");
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn an_input_gets_several_sources(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        click(cx, "add-input");
        // this list has nothing found by chance: it's always there
        click(cx, "choice-Show as an output in other apps");
        let new = config(&view, cx).inputs.swap_remove(1);
        assert_eq!((new.name.as_str(), &new.to), ("Input", &vec!["out".to_owned()]));
        assert!(read(&view, cx, |m| m.menu.is_some()), "it stays open for more");
        // an app that isn't there: nothing is recorded
        let from = From::App("no-such-app".into());
        view.update(cx, |m, _| m.toggle_source(1, from.clone(), "No such app")).unwrap();
        let sources: Vec<_> = config(&view, cx).inputs[1].sources.iter().map(|s| s.from.clone()).collect();
        assert_eq!(sources, [From::Output, from]);
        cx.simulate_keystrokes("escape");
        // both have a volume now
        cx.run_until_parked();
        let slider = cx.debug_bounds("fader-source-2").expect("no volume").center();
        cx.simulate_mouse_down(slider, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(point(slider.x - px(99.), slider.y), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(slider, MouseButton::Left, Modifiers::none());
        assert_eq!(config(&view, cx).inputs[1].sources[1].gain, Level::MIN_DB);
        click(cx, "add-source-1");
        click(cx, "choice-Show as an output in other apps");
        assert_eq!(config(&view, cx).inputs[1].sources.len(), 1);
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn buses_come_go_and_change_names(cx: &mut TestAppContext) {
        let file = std::env::temp_dir().join(format!("busmix-ui-test-{}.toml", std::process::id()));
        let (view, cx) = open(Some(file.clone()), cx);
        let names = |cx: &mut VisualTestContext| -> Vec<String> {
            config(&view, cx).buses.into_iter().map(|b| b.name).collect()
        };
        click(cx, "menu-bus-1");
        click(cx, "choice-Rename");
        cx.simulate_input("Team calls");
        cx.simulate_keystrokes("enter");
        assert_eq!(names(cx), ["Out", "Team calls", "Second"]);
        // cancelled, left empty, and ended by a click
        click(cx, "menu-bus-1");
        click(cx, "choice-Rename");
        cx.simulate_input("x");
        cx.simulate_keystrokes("escape");
        click(cx, "menu-bus-1");
        click(cx, "choice-Rename");
        cx.simulate_keystrokes("backspace enter");
        assert_eq!(names(cx)[1], "Team calls");
        click(cx, "menu-input-0");
        click(cx, "choice-Rename");
        cx.simulate_input("Guitar");
        click(cx, "mute-bus-2");
        assert_eq!(config(&view, cx).inputs[0].name, "Guitar");
        assert!(read(&view, cx, |m| m.renaming.is_none()));

        click(cx, "menu-bus-1");
        click(cx, "choice-Duplicate");
        assert_eq!(config(&view, cx).inputs[0].to.len(), 2, "the copy gets the same");
        click(cx, "menu-bus-1");
        click(cx, "choice-Remove bus");
        assert_eq!(names(cx), ["Out", "Second", "Team calls 2"]);
        // a click beside the list closes it, and does nothing else
        click(cx, "menu-bus-2");
        click(cx, "mute-input-0");
        assert!(read(&view, cx, |m| m.menu.is_none()) && !config(&view, cx).inputs[0].mute);

        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        let saved = Config::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!(saved, config(&view, cx));
        assert_eq!(saved.inputs[0].name, "Guitar");
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn effects_are_set_in_their_panel(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let drag = |cx: &mut VisualTestContext, name: &'static str, x: f32, y: f32| {
            cx.run_until_parked();
            let from = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}")).center();
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(point(from.x + px(x), from.y + px(y)), MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        };
        let input = |cx: &mut VisualTestContext| config(&view, cx).inputs.swap_remove(0);
        assert!(cx.debug_bounds("effects-gate-0").is_some());
        click(cx, "effects-gate-0");
        assert!(!input(cx).gate.on, "opening the panel changes nothing");
        ["switch-gate", "switch-equalizer", "switch-compressor"].into_iter().for_each(|s| click(cx, s));
        let now = input(cx);
        assert!(now.gate.on && now.equalizer.on && now.compressor.on);

        // all the way, and back with a double click
        drag(cx, "dial-GateThreshold", 900., 0.);
        assert_eq!(input(cx).gate.threshold, 0.0);
        drag(cx, "dial-Ratio", -900., 0.);
        assert_eq!(input(cx).compressor.ratio, 1.0);
        let ratio = cx.debug_bounds("dial-Ratio").unwrap().center();
        for clicks in 1..=2 {
            let (button, modifiers) = (MouseButton::Left, Modifiers::none());
            cx.simulate_event(gpui::MouseDownEvent {
                position: ratio,
                button,
                modifiers,
                click_count: clicks,
                first_mouse: false,
            });
            cx.simulate_mouse_up(ratio, button, modifiers);
        }
        assert_eq!(input(cx).compressor.ratio, 3.0);

        // a point goes both ways: up by a sixth of the graph is 6 dB, right by a third is ten times the frequency
        drag(cx, "point-Low", 340. / 3., -140. / 6.);
        let now = input(cx).equalizer;
        assert!((now.low_gain - 6.0).abs() < 0.3 && now.low == 1000.0, "{now:?}");
        drag(cx, "point-Cut", 340. / 6., -50.);
        let now = input(cx).equalizer;
        assert!(now.cutting && (245.0..262.0).contains(&now.cut), "{now:?}");
        click(cx, "band-Cut");
        assert!(!input(cx).equalizer.cutting);

        click(cx, "effects-reset");
        assert_eq!(input(cx), Config::parse(SETUP).unwrap().inputs[0]);
        cx.simulate_keystrokes("escape");
        assert!(read(&view, cx, |m| m.menu.is_none()));
        // the panel is gone, and its places are free again
        click(cx, "effects-equalizer-0");
        click(cx, "effects-close");
        assert!(read(&view, cx, |m| m.menu.is_none()));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn sound_settings_can_be_tried_one_after_the_other(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        click(cx, "sound");
        for (choice, rate, buffer) in [
            ("choice-128 samples", 48_000, 128),
            ("choice-96 kHz", 96_000, 128),
            ("choice-44.1 kHz", 44_100, 128),
            ("choice-1024 samples", 44_100, 1024),
        ] {
            click(cx, choice);
            assert_eq!(config(&view, cx).sound, busmix_io::Sound { rate, buffer });
            assert!(read(&view, cx, |m| m.menu.is_some()), "it stays open");
        }
        cx.simulate_keystrokes("escape");
        assert!(read(&view, cx, |m| m.menu.is_none()));
    }

    #[test]
    fn fader_positions_and_levels_match() {
        for db in [-60.0, -40.0, -12.0, 0.0, 6.0, 12.0] {
            assert!((decibels(position(db)) - db).abs() < 0.01);
        }
    }
}

//! What a strip does to the sound: its button and the badges that say what's in use, from the design (FigCraft, "Simpler
//! strips"), and the window where it's set (FigCraft, "Options window").

use crate::effects::{Effect, Shown};
use crate::look::*;
use crate::loudness::Course;
use crate::mixer::{Fader, List, Menu, Mixer};
use crate::plugins::Picker;
use busmix_io::Strip;
use busmix_io::engine::{Level, Mix};
use gpui::{
    AnyElement, App, Bounds, Context, Div, Entity, MouseButton, MouseDownEvent, Role, Stateful, TitlebarOptions,
    Toggled, Window, WindowBounds, WindowOptions, deferred, div, point, prelude::*, px, rgb, size,
};
use std::sync::atomic::Ordering::Relaxed;

/// How large its window is at first, and how small it can get
pub const OPTIONS: (f32, f32) = (984.0, 388.0);
const SMALLEST: (f32, f32) = (800.0, 388.0);
/// The height of its title bar, where it's ours
const BAR: f32 = if cfg!(target_os = "macos") { 36.0 } else { 0.0 };
/// Around what's in it
pub const EDGE: f32 = 16.0;
/// Where a tab's content begins
const TOP: f32 = BAR + 50.0;

/// Something a strip can do to the sound
struct Use {
    id: &'static str,
    short: &'static str,
    name: &'static str,
    /// Where it's set
    panel: List,
    on: bool,
    /// It's on, but doesn't work
    wrong: bool,
}

pub fn fader(strip: Strip) -> Fader {
    match strip {
        Strip::Input(i) => Fader::Input(i),
        Strip::Bus(b) => Fader::Bus(b),
    }
}

impl Mixer {
    /// All of a strip, in the order the sound goes through them
    fn uses(&self, strip: Strip) -> Vec<Use> {
        let (controls, fader) = (self.controls(), fader(strip));
        // the insert and plugins rest on a strip with more channels
        let wide = self.layout.channels(strip) > 2;
        let mut uses = vec![];
        for effect in Effect::all(strip) {
            let (id, short, name) = effect.names();
            let on = effect.on(strip.effects(controls)).load(Relaxed);
            uses.push(Use { id, short, name, panel: List::Effects(strip), on, wrong: false });
            if let Effect::Compressor = effect {
                let on = !wide && self.has_insert(strip);
                let wrong =
                    on && [Fader::Send(strip), Fader::Return(strip)].iter().any(|e| self.end_problem(*e).is_some());
                let panel = List::Insert(strip);
                uses.push(Use { id: "insert", short: "Insert", name: "Insert", panel, on, wrong });
                let all = self.plugins_of(fader);
                let wrong = !wide && all.iter().any(|p| self.condition(p.key).is_problem());
                let on = wrong || !wide && all.iter().any(|p| p.on);
                let panel = List::Plugins(fader);
                uses.push(Use { id: "plugins", short: "Plug", name: "Plugins", panel, on, wrong });
            }
        }
        let routes = fader.routes(controls);
        let on = routes.is_some_and(|r| {
            self.layout.buses.iter().any(|b| r.grid(b.index).is_some() || r.mix(b.index) != Mix::Plain)
        });
        let panel = List::Matrix(fader);
        uses.push(Use { id: "matrix", short: "Matrix", name: "Changed channels", panel, on, wrong: false });
        if let Strip::Bus(b) = strip {
            let (panel, on) = (List::Delay(b), controls.buses[b].lag.on.load(Relaxed));
            uses.push(Use { id: "delay", short: "Delay", name: "Delay", panel, on, wrong: false });
        }
        let (panel, on) = (List::Loudness(strip), self.session.is_measured(strip));
        uses.push(Use { id: "loudness", short: "LUFS", name: "Loudness is measured", panel, on, wrong: false });
        uses
    }

    pub fn open_options(&mut self, panel: List, window: &mut Window, cx: &mut Context<Self>) {
        self.matrix_to = None;
        self.open_menu(panel, window, cx);
    }

    /// The button on a strip, and what's in use
    pub fn options(&self, strip: Strip, name: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (uses, key) = (self.uses(strip), fader(strip).key());
        let first = uses.iter().find(|u| u.wrong).map_or(List::Effects(strip), |u| u.panel);
        let open =
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| this.open_options(first, window, cx);
        let label = format!("{name}: effects, insert, plugins, channels, analyzer and loudness");
        let button = self
            .pressable(format!("options-{key}"), Role::Button, label, open, cx)
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(BUTTON))
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .hover(|s| s.opacity(0.85))
            .bg(rgb(BUTTON))
            .text_color(rgb(SECONDARY))
            .text_size(px(11.))
            .child("Options");
        let badges = uses.into_iter().filter(|u| u.on).map(|u| {
            let (back, front) = if u.wrong { SOLOED } else { (HIGHLIGHT, TEXT) };
            let label = format!("{name}: {}, {}", u.name, if u.wrong { "on, needs a look" } else { "on" });
            let open = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.open_options(u.panel, window, cx)
            };
            self.pressable(format!("badge-{}-{key}", u.id), Role::Button, label, open, cx)
                .flex_none()
                .h(px(13.))
                .px(px(2.))
                .flex()
                .items_center()
                .rounded(px(3.))
                .border_1()
                .border_color(rgb(back))
                .focus_visible(|s| s.border_color(rgb(if u.wrong { front } else { TEXT })))
                .hover(|s| s.opacity(0.85))
                .bg(rgb(back))
                .text_color(rgb(front))
                .text_size(px(9.))
                .line_height(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(u.short)
        });
        let badges: Vec<_> = badges.collect();
        // there's always room for two rows, and hardly ever a third
        let badges = div().min_h(px(29.)).flex().flex_wrap().content_start().gap(px(3.)).children(badges);
        div().flex_none().flex().flex_col().gap(px(6.)).child(button).child(badges)
    }

    /// The tabs, with the one that's shown, and what can be done there
    fn option_tabs(&self, strip: Strip, shown: List, action: Option<AnyElement>, cx: &mut Context<Self>) -> Div {
        let (uses, fader) = (self.uses(strip), fader(strip));
        let delay = match strip {
            Strip::Bus(b) => Some(("delay", "Delay", List::Delay(b))),
            Strip::Input(_) => None,
        };
        let tabs = [
            ("effects", "Effects", List::Effects(strip)),
            ("insert", "Insert", List::Insert(strip)),
            ("plugins", "Plugins", List::Plugins(fader)),
            ("matrix", "Matrix", List::Matrix(fader)),
        ];
        let last = [("analyzer", "Analyzer", List::Analyzer(strip)), ("loudness", "Loudness", List::Loudness(strip))];
        let tabs = tabs.into_iter().chain(delay).chain(last).map(|(id, name, panel)| {
            let here = panel == shown;
            let on = uses.iter().any(|u| u.panel == panel && u.on);
            let wrong = uses.iter().any(|u| u.panel == panel && u.wrong);
            let more = if wrong {
                ", needs a look"
            } else if on {
                ", in use"
            } else {
                ""
            };
            let open = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                if !here {
                    this.open_options(panel, window, cx);
                }
            };
            let dot = div().size(px(5.)).rounded_full().bg(rgb(if wrong { SOLOED.0 } else { LIT.0 }));
            self.pressable(format!("tab-{id}"), Role::Tab, format!("{name}{more}"), open, cx)
                .aria_toggled(if here { Toggled::True } else { Toggled::False })
                .flex_none()
                .h(px(26.))
                .flex()
                .items_center()
                .gap(px(5.))
                .border_b_2()
                .border_color(if here { rgb(LIT.0).into() } else { gpui::transparent_black() })
                .hover(|s| s.text_color(rgb(TEXT)))
                .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
                .text_size(px(12.))
                .text_color(rgb(if here { TEXT } else { SECONDARY }))
                .child(name)
                .children(on.then_some(dot))
        });
        let action = div().flex_1().h_full().flex().items_center().justify_end().children(action);
        let row = div().flex_none().h(px(26.)).flex().gap(px(20.)).border_b_1().border_color(rgb(LINE));
        let tabs: Vec<_> = tabs.collect();
        row.children(tabs).child(action)
    }
}

/// The window with a strip's options.
pub struct Options {
    mixer: Entity<Mixer>,
    /// The name in its title bar
    title: String,
}

impl Render for Options {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        let shown = self.mixer.update(cx, |mixer, cx| mixer.draw_options(window, cx));
        let Some((title, content)) = shown else { return div().into_any_element() };
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        content
    }
}

/// Drawn by us, like that of the mixer's window
fn title_bar(name: &str) -> impl IntoElement + use<> {
    div()
        .id("options-title")
        .flex_none()
        .h(px(BAR))
        // not under the buttons
        .px(px(80.))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(TITLE_BAR))
        .text_size(px(13.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .on_mouse_down(MouseButton::Left, |e, window, _| {
            if e.click_count == 2 { window.titlebar_double_click() } else { window.start_window_move() }
        })
        .child(div().min_w_0().truncate().child(name.to_owned()))
}

/// A button that's only its text
pub fn link(button: Stateful<Div>) -> Stateful<Div> {
    button
        .rounded(px(3.))
        .text_size(px(11.))
        .text_color(rgb(SECONDARY))
        .hover(|s| s.text_color(rgb(TEXT)))
        .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
}

/// Below the mixer's window, or as far below its top as the screen allows
fn first_place(window: &Window, cx: &App) -> WindowBounds {
    let mixer = window.bounds();
    let size = size(px(OPTIONS.0), px(OPTIONS.1));
    let Some(screen) = window.display(cx).map(|d| d.visible_bounds()) else {
        return WindowBounds::Windowed(Bounds::centered(None, size, cx));
    };
    let within = |at: gpui::Pixels, low: gpui::Pixels, high: gpui::Pixels| at.min(high).max(low);
    let x = within(mixer.left(), screen.left(), screen.right() - size.width);
    let y = within(mixer.bottom(), screen.top(), screen.bottom() - size.height);
    WindowBounds::Windowed(Bounds::new(point(x, y), size))
}

impl Mixer {
    /// Whether this is the window with a strip's options
    pub fn has_options(&self, window: &Window) -> bool {
        self.options_window == Some(window.window_handle())
    }

    /// Shows a tab, or a list that opens from one, in the window for that.
    pub fn show_options(&mut self, list: List, window: &mut Window, cx: &mut Context<Self>) {
        let Some((strip, tab)) = list.tab() else { return };
        let before = self.options.take().and_then(|m| m.list.tab()).map(|(_, tab)| tab);
        (self.picker, self.reach, self.problem) = (None, None, None);
        self.finish_naming(cx);
        self.typing_late = None;
        let here = self.has_options(window);
        let focus = if list == tab { self.options_focus.clone() } else { cx.focus_handle() };
        if here {
            window.focus(&focus, cx);
        }
        self.options = Some(Menu { list, found: None, device: None, volume: None, focus, before: None });
        if before != Some(tab) {
            self.ends = [Level::MIN_DB; 2];
            self.shown = Shown::default();
            self.course = Course::default();
            self.shown.update(strip.effects(self.session.controls()), 0.0);
        }
        match list {
            List::Picker(_) => {
                self.picker = Some(Picker::new(window, cx));
                self.session.look_for_plugins(false);
            }
            List::End(_) => self.find_devices(list, cx),
            _ => {}
        }
        if !here {
            self.open_options_window(window, cx);
        }
        cx.notify();
    }

    fn open_options_window(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(options) = self.options_window {
            cx.defer(move |cx| {
                let _ = options.update(cx, |_, window, _| window.activate_window());
            });
            return;
        }
        if std::mem::replace(&mut self.options_opening, true) {
            return;
        }
        let options = WindowOptions {
            window_bounds: Some(self.options_bounds.unwrap_or_else(|| first_place(window, cx))),
            window_min_size: Some(size(px(SMALLEST.0), px(SMALLEST.1))),
            titlebar: Some(TitlebarOptions {
                title: Some("Options".into()),
                appears_transparent: cfg!(target_os = "macos"),
                traffic_light_position: Some(point(px(14.), px(12.))),
            }),
            ..Default::default()
        };
        let mixer = cx.entity();
        let opened = cx.open_window(options, move |window, cx| {
            let view = cx.new(|_| Options { mixer: mixer.clone(), title: String::new() });
            mixer.update(cx, |mixer, cx| mixer.options_in(&view, window, cx));
            view
        });
        cx.spawn(async move |this, cx| {
            let Err(e) = opened.await else { return };
            let _ = this.update(cx, |this, cx| {
                (this.options, this.options_opening) = (None, false);
                this.problem = Some(format!("the options have no window: {e}"));
                cx.notify();
            });
        })
        .detach();
    }

    fn options_in(&mut self, view: &Entity<Options>, window: &mut Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        (self.options_window, self.options_opening) = (Some(handle), false);
        cx.on_focus_lost(window, |this, window, cx| {
            let focus = this.options.as_ref().map_or(&this.options_focus, |m| &m.focus).clone();
            window.focus(&focus, cx);
        })
        .detach();
        let bounds = |this: &mut Self, window: &mut Window, _: &mut Context<Self>| {
            this.options_bounds = Some(window.window_bounds());
        };
        cx.observe_window_bounds(window, bounds).detach();
        cx.observe_release(view, move |this, _, cx| {
            // unless there's another one already
            if this.options_window == Some(handle) {
                this.close_options(cx);
            }
        })
        .detach();
        window.focus(&self.options_focus, cx);
    }

    pub fn close_options(&mut self, cx: &mut Context<Self>) {
        self.finish_naming(cx);
        (self.options, self.picker, self.reach) = (None, None, None);
        if let Some(options) = self.options_window.take() {
            self.drag = None;
            // it may be what's asking
            cx.defer(move |cx| {
                let _ = options.update(cx, |_, window, _| window.remove_window());
            });
        }
        cx.notify();
    }

    /// One step back: from a list to its tab, and from there out.
    pub fn leave_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((list, (_, tab))) = self.options.as_ref().and_then(|m| Some((m.list, m.list.tab()?))) else { return };
        if self.reach.take().is_some() {
            cx.notify();
        } else if list != tab {
            self.show_options(tab, window, cx);
        } else {
            self.close_options(cx);
        }
    }

    /// The room for a tab's content
    pub fn options_room(&self) -> [f32; 2] {
        let size = self.options_size;
        [f32::from(size.width) - 2.0 * EDGE, f32::from(size.height) - TOP - EDGE]
    }

    /// What's in the window, and its title. None if there's nothing to show any more: then it closes.
    fn draw_options(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<(String, AnyElement)> {
        self.update_options();
        self.options_size = window.viewport_size();
        let about = self.options.as_ref().and_then(|m| Some((m.list, m.list.tab()?)));
        let named = about.and_then(|(list, (strip, tab))| {
            let name = match strip {
                Strip::Input(i) => self.layout.input(i)?.name.clone(),
                Strip::Bus(b) => self.layout.bus(b)?.name.clone(),
            };
            Some((list, strip, tab, name))
        });
        let Some((list, strip, tab, name)) = named else {
            self.close_options(cx);
            return None;
        };
        if let List::Analyzer(_) = tab {
            self.spectrum.paint_past(window, cx);
        }
        let (action, content) = match tab {
            List::Effects(_) => self.effects_panel(strip, cx),
            List::Analyzer(_) => self.analyzer_panel(strip, cx),
            List::Delay(bus) => self.lag_panel(bus, cx),
            List::Loudness(_) => self.loudness_panel(strip, cx),
            List::Plugins(fader) => (None, self.plugin_panel(fader, &name, cx)),
            List::Matrix(fader) => self.matrix_panel(fader, cx),
            _ => self.insert_panel(strip, &name, cx),
        };
        // these have the margins of a popup themselves
        let content = match tab {
            List::Effects(_) | List::Analyzer(_) | List::Delay(_) | List::Loudness(_) => content,
            _ => {
                let all = div().id("options-rows").size_full().overflow_scroll().px(px(1.)).pb(px(1.));
                all.child(div().flex().child(div().flex_none().child(content))).into_any_element()
            }
        };
        let menu = self.options.as_ref()?;
        let list = match list {
            List::Picker(fader) => Some((TOP, self.picker_panel(fader, &name, &menu.focus, cx))),
            List::End(end) => Some((self.below_end(end), self.list(menu, cx))),
            List::Channels(end) => Some((self.below_end(end), self.channel_panel(end, &menu.focus, cx))),
            _ => None,
        };
        let presets = matches!(tab, List::Effects(_)) && matches!(menu.list, List::Presets(_));
        let list = if presets { Some((TOP - 10.0, self.presets_panel(strip, &menu.focus, cx))) } else { list };
        let list = list.map(|(top, list)| {
            let leave = cx.listener(|this, _: &MouseDownEvent, window, cx| this.leave_options(window, cx));
            let cover = div().id("options-cover").absolute().top_0().left_0().size_full().occlude();
            let cover = deferred(cover.on_mouse_down(MouseButton::Left, leave)).with_priority(1);
            let place = div().absolute().top(px(top));
            let place = if presets { place.right(px(EDGE)) } else { place.left(px(EDGE)) };
            [cover.into_any_element(), place.child(list).into_any_element()]
        });
        let tabs = div().flex_none().px(px(EDGE)).pt(px(10.)).pb(px(14.));
        let view = div()
            .id("options")
            .role(Role::Dialog)
            .aria_label(format!("Options of {name}"))
            .track_focus(&self.options_focus)
            .on_key_down(cx.listener(Self::key))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(POPUP))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .line_height(px(16.))
            .child(self.watch(cx))
            .children(self.drag.is_some().then(|| self.follow(cx)))
            .children(cfg!(target_os = "macos").then(|| title_bar(&name)))
            .child(tabs.child(self.option_tabs(strip, tab, action, cx)))
            .child(div().flex_1().min_h_0().child(content))
            .children(list.into_iter().flatten());
        Some((name, view.into_any_element()))
    }

    /// Where a list for an end of an insert opens: under that
    fn below_end(&self, end: Fader) -> f32 {
        TOP + if matches!(end, Fader::Send(_)) { 80.0 } else { 164.0 }
    }
}

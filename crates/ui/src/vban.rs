//! The panels for VBAN streams, from the design (FigCraft, "VBAN"): choosing one, one that plays, and a bus that's sent.

use crate::effects::bar;
use crate::field::{Ended, Field};
use crate::look::*;
use crate::mixer::{Held, List, Mixer};
use crate::plugins::{line, small};
use crate::strips::{TICK, icon};
use busmix_io::{From, Place, Sent, SourcePlace, Vban, VbanSource, VbanStream, stream_name, vban_address};
use gpui::{
    AccessibleAction, AnyElement, Context, Div, Entity, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, Role,
    SharedString, Toggled, Window, div, prelude::*, px, rgb,
};
use std::net::Ipv4Addr;

const WIDTH: f32 = 360.0;
/// What's between its margins
const INNER: f32 = 328.0;
const KNOB_WIDTH: f32 = 12.0;
const SHORTEST: u32 = 5;
const LONGEST: u32 = 200;

/// What can be typed
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Typed {
    Port,
    /// Of a stream that isn't arriving yet
    Name,
    From,
    /// Of a place that a bus is sent to, by both numbers. The one after the last is new.
    PlaceAddress(usize, usize),
    PlacePort(usize, usize),
    PlaceName(usize, usize),
}

impl Typed {
    fn name(self) -> &'static str {
        match self {
            Typed::Port | Typed::PlacePort(..) => "Port",
            Typed::Name | Typed::PlaceName(..) => "Stream name",
            Typed::From | Typed::PlaceAddress(..) => "Address",
        }
    }
    fn id(self) -> String {
        match self {
            Typed::Port => "vban-port".into(),
            Typed::Name => "vban-name".into(),
            Typed::From => "vban-from".into(),
            Typed::PlaceAddress(_, n) => format!("vban-address-{n}"),
            Typed::PlacePort(_, n) => format!("vban-port-{n}"),
            Typed::PlaceName(_, n) => format!("vban-name-{n}"),
        }
    }
}

/// What the panels show, and what's being typed in them
#[derive(Default)]
pub struct Panels {
    pub known: Vban,
    /// The sources that are streams
    pub sources: Vec<(usize, VbanSource)>,
    /// The buses that can't be sent, and why
    pub problems: Vec<(usize, String)>,
    /// This computer, as others see it
    address: Option<Ipv4Addr>,
    editing: Option<(Typed, Entity<Field>)>,
    /// What's wrong with what was typed last
    wrong: Option<(Typed, String)>,
    /// A stream that isn't arriving yet
    name: String,
    from: String,
    /// A place that has no address yet
    new: Option<Place>,
}

impl Panels {
    /// Begins with a panel. Anything typed before is over.
    pub fn look(&mut self) {
        (self.address, self.wrong, self.new) = (vban_address(), None, None);
        (self.name, self.from) = Default::default();
    }
    /// Takes what's being typed, as the panel closes.
    pub fn finish(&self, cx: &mut Context<Mixer>) {
        if let Some((_, field)) = &self.editing {
            field.update(cx, |field, cx| field.end(true, cx));
        }
    }
}

/// Where a delay is on its slider, 0 to 1. Short ones have more room.
fn delay_position(delay: u32) -> f32 {
    (delay.clamp(SHORTEST, LONGEST) - SHORTEST) as f32 / (LONGEST - SHORTEST) as f32
}
fn position(delay: u32) -> f32 {
    delay_position(delay).sqrt()
}
pub fn delay_at(position: f32) -> u32 {
    SHORTEST + (position.clamp(0.0, 1.0).powi(2) * (LONGEST - SHORTEST) as f32).round() as u32
}

fn text(size: f32, colour: u32) -> Div {
    div().text_size(px(size)).text_color(rgb(colour))
}
/// The first line of a panel, and what there is to say about it
fn state(state: impl Into<SharedString>, colour: u32, about: impl Into<SharedString>) -> Div {
    div()
        .child(text(13., colour).truncate().font_weight(gpui::FontWeight::MEDIUM).child(state.into()))
        .child(text(11., SECONDARY).pt(px(6.)).line_height(px(13.)).child(about.into()))
}
fn part() -> Div {
    div().px(px(15.)).py(px(12.))
}
fn port_taken(problem: &str) -> bool {
    problem.starts_with("port ") && problem.ends_with(" is taken")
}
fn capital(text: &str) -> String {
    let mut rest = text.chars();
    rest.next().map_or_else(String::new, |c| c.to_uppercase().to_string() + rest.as_str())
}

impl Mixer {
    fn stream_place(&self, source: usize) -> Option<(usize, &SourcePlace, &VbanStream)> {
        self.layout.inputs.iter().find_map(|i| {
            let place = i.sources.iter().find(|s| s.index == source)?;
            if let From::Vban(stream) = &place.from { Some((i.index, place, stream)) } else { None }
        })
    }

    /// The row on a strip under a stream, or for a bus that's sent. It leads to the panel.
    fn vban_row(
        &self,
        id: String,
        name: Option<&'static str>,
        (state, colour): (String, u32),
        list: List,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(list, window, cx);
        };
        let row = self
            .pressable(id, Role::Button, format!("VBAN: {state}"), press, cx)
            .flex_none()
            .h(px(20.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(3.))
            .hover(|s| s.bg(rgb(BUTTON)))
            .focus_visible(|s| s.bg(rgb(BUTTON)))
            .children(name.map(|name| div().flex_none().child(name)));
        let state = div().min_w_0().truncate().text_color(rgb(colour)).child(state);
        row.child(state.when(name.is_some(), |s| s.ml_auto())).into_any_element()
    }

    /// Who sends a stream, or why it isn't heard
    pub fn stream_state(&self, source: &SourcePlace, cx: &mut Context<Self>) -> Option<AnyElement> {
        let From::Vban(stream) = &source.from else { return None };
        let state = match &self.status.sources[source.index].problem {
            None => (stream.address.to_string(), SECONDARY),
            Some(problem) if problem.starts_with("nothing") => ("Nothing arriving".into(), SOLOED.0),
            Some(problem) if port_taken(problem) => ("Port taken".into(), PROBLEM),
            Some(problem) => (capital(problem), PROBLEM),
        };
        let (id, list) = (format!("vban-source-{}", source.index), List::Stream(source.index));
        Some(self.vban_row(id, None, state, list, cx))
    }

    /// Where a bus is sent
    pub fn sent_state(&self, bus: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sent = &self.layout.bus(bus).filter(|b| b.vban.on)?.vban;
        let state = match (self.vban.problems.iter().find(|(b, _)| *b == bus), sent.places.len()) {
            (Some(_), _) => ("Not sent".into(), PROBLEM),
            (_, 0) => ("No address yet".into(), SOLOED.0),
            (_, 1) => ("1 place".into(), SECONDARY),
            (_, n) => (format!("{n} places"), SECONDARY),
        };
        Some(self.vban_row(format!("vban-bus-{bus}"), Some("VBAN"), state, List::Sent(bus), cx))
    }

    pub fn update_vban(&mut self) {
        let session = &self.session;
        self.vban.known = session.vban();
        let sources = self.layout.inputs.iter().flat_map(|i| &i.sources);
        self.vban.sources = sources.filter_map(|s| Some((s.index, session.vban_source(s.index)?))).collect();
        let sent = self.layout.buses.iter().filter(|b| b.vban.sends());
        self.vban.problems = sent.filter_map(|b| Some((b.index, session.vban_problem(&b.id)?))).collect();
        #[cfg(feature = "pictures")]
        self.pretend_vban();
    }
    /// Streams that seem to arrive
    #[cfg(feature = "pictures")]
    fn pretend_vban(&mut self) {
        let stream = |name: &str, end| VbanStream { name: name.into(), address: Ipv4Addr::new(192, 168, 1, end) };
        self.vban.address = Some(Ipv4Addr::new(192, 168, 1, 10));
        self.vban.known = Vban::default();
        self.vban.problems.clear();
        for (index, source) in &mut self.vban.sources {
            let slot = &mut self.status.sources[*index];
            slot.problem = self.pretend_taken.then(|| "port 6980 is taken".into());
            (source.format, source.lost) = (Some("48 kHz, 16 bit, stereo".into()), 3);
        }
        if !self.pretend_quiet {
            self.vban.known.arriving = vec![
                (stream("Music", 31), "44.1 kHz, 24 bit, stereo".into()),
                (stream("Stream1", 20), "48 kHz, 16 bit, stereo".into()),
                (stream("Surround", 31), "48 kHz, 24 bit, 8 channels".into()),
            ];
        }
    }

    // typing

    fn typed_now(&self, what: Typed) -> String {
        let place = |bus: usize, n: usize| {
            let there = self.session.layout().bus(bus).and_then(|b| b.vban.places.get(n).cloned());
            (there.is_some(), there.or(self.vban.new.clone()))
        };
        match what {
            Typed::Port => self.session.layout().vban_port.to_string(),
            Typed::Name => self.vban.name.clone(),
            Typed::From => self.vban.from.clone(),
            Typed::PlaceAddress(bus, n) => match place(bus, n) {
                (true, Some(place)) => place.address.to_string(),
                _ => String::new(),
            },
            Typed::PlacePort(bus, n) => place(bus, n).1.map_or_else(String::new, |p| p.port.to_string()),
            Typed::PlaceName(bus, n) => place(bus, n).1.map_or_else(String::new, |p| p.name),
        }
    }

    /// Takes what was typed.
    fn type_vban(&mut self, what: Typed, text: &str) -> busmix_io::Result<()> {
        let port = || text.parse::<u16>().map_err(|_| "The port can be 1024 to 65535".to_owned());
        let address = || text.parse::<Ipv4Addr>().map_err(|_| "Use an address such as 192.168.1.20".to_owned());
        match what {
            Typed::Port => return self.session.set_vban_port(port()?),
            Typed::Name => self.vban.name = text.into(),
            Typed::From => self.vban.from = text.into(),
            Typed::PlaceAddress(_, _) if text.is_empty() => {}
            Typed::PlaceAddress(bus, n) => {
                let address = address()?;
                self.change_place(bus, n, |p| p.address = address)?;
            }
            Typed::PlacePort(bus, n) => {
                let port = port()?;
                self.change_place(bus, n, |p| p.port = port)?;
            }
            Typed::PlaceName(bus, n) => self.change_place(bus, n, |p| p.name = text.into())?,
        }
        Ok(())
    }

    fn change_sent(&self, bus: usize, change: impl FnOnce(&mut Sent)) -> busmix_io::Result<()> {
        // it may be gone by the time the field lets go of the keyboard
        let Some(mut sent) = self.session.layout().bus(bus).map(|b| b.vban.clone()) else { return Ok(()) };
        change(&mut sent);
        self.session.set_vban(bus, sent)
    }
    /// Changes a place. A new one is used as soon as it has an address.
    fn change_place(&mut self, bus: usize, n: usize, change: impl FnOnce(&mut Place)) -> busmix_io::Result<()> {
        let count = self.session.layout().bus(bus).map_or(0, |b| b.vban.places.len());
        if n < count {
            return self.change_sent(bus, |sent| change(&mut sent.places[n]));
        }
        let Some(new) = &self.vban.new else { return Ok(()) };
        let mut place = new.clone();
        change(&mut place);
        if place.address.is_unspecified() {
            // the rest can be checked already
            Place { address: Ipv4Addr::LOCALHOST, ..place.clone() }.check()?;
            self.vban.new = Some(place);
            return Ok(());
        }
        self.change_sent(bus, |sent| sent.places.push(place))?;
        self.vban.new = None;
        Ok(())
    }

    fn edit_vban(&mut self, what: Typed, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.typed_now(what);
        let field = cx.new(|cx| Field::new(&text, what.name(), window, cx));
        cx.subscribe_in(&field, window, move |this, field, ended, window, cx| {
            if let Ended::With(new) = ended {
                let done = if *new == text { Ok(()) } else { this.type_vban(what, new) };
                this.vban.wrong = done.err().map(|why| (what, why));
            }
            // another one may have been started by the click that ended this one
            if this.vban.editing.as_ref().is_some_and(|(_, now)| now == field) {
                let had_keyboard = field.read(cx).is_focused(window);
                this.vban.editing = None;
                if let Some(menu) = this.menu.as_ref().filter(|_| had_keyboard) {
                    window.focus(&menu.focus.clone(), cx);
                }
            }
            cx.notify();
        })
        .detach();
        self.vban.editing = Some((what, field));
        cx.notify();
    }

    /// A value to click and then type
    fn vban_field(&self, what: Typed, width: f32, cx: &mut Context<Self>) -> Div {
        let content = match &self.vban.editing {
            Some((now, field)) if *now == what => div().py(px(2.)).child(field.clone()).into_any_element(),
            _ => {
                let text = self.typed_now(what);
                let (shown, colour) = if text.is_empty() { (what.name().into(), OFF) } else { (text, TEXT) };
                let label = format!("{}: {shown}. Changes it", what.name());
                self.pressable(what.id(), Role::Button, label, move |this, w, cx| this.edit_vban(what, w, cx), cx)
                    .cursor_text()
                    .h(px(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(rgb(POPUP_BORDER))
                    .focus_visible(|s| s.border_color(rgb(PHYSICAL.0)))
                    .bg(rgb(WINDOW))
                    .child(div().min_w_0().truncate().text_color(rgb(colour)).child(shown))
                    .into_any_element()
            }
        };
        div().flex_none().w(px(width)).text_size(px(12.)).child(content)
    }
    fn vban_wrong(&self, is: impl Fn(Typed) -> bool) -> Option<Div> {
        let (_, why) = self.vban.wrong.as_ref().filter(|(what, _)| is(*what))?;
        Some(text(11., PROBLEM).pt(px(5.)).line_height(px(13.)).child(why.clone()))
    }

    /// Where streams come in, for all inputs
    fn port_part(&self, here: Option<Ipv4Addr>, cx: &mut Context<Self>) -> Div {
        let here = here.map(|a| format!(" This computer is {a}.")).unwrap_or_default();
        let label = text(12., SECONDARY).child("Listens on port");
        part()
            .child(div().flex().items_center().justify_between().child(label).child(self.vban_field(
                Typed::Port,
                68.,
                cx,
            )))
            .children(self.vban_wrong(|w| w == Typed::Port))
            .child(
                text(11., SECONDARY)
                    .pt(px(9.))
                    .line_height(px(13.))
                    .child(format!("The port is the same for all inputs.{here}")),
            )
    }
    fn port_problem(problem: &str) -> Div {
        let about = if port_taken(problem) {
            "Another program on this computer uses it, such as Voicemeeter. Choose another port here, and the same one \
             where it is sent from."
        } else {
            "Nothing can arrive until that's solved."
        };
        state(capital(problem), PROBLEM, about)
    }

    // choosing

    /// Adds a stream to an input, or removes it.
    fn toggle_stream(&mut self, input: usize, stream: VbanStream) {
        let name = stream.name.clone();
        self.problem = self.toggle_source(input, From::Vban(stream), &name).err();
    }

    fn add_typed_stream(&mut self, input: usize) {
        let Ok(address) = self.vban.from.parse() else {
            self.vban.wrong = Some((Typed::From, "Use an address such as 192.168.1.20".into()));
            return;
        };
        let stream = VbanStream { name: self.vban.name.clone(), address };
        if let Err(why) = stream.check() {
            self.vban.wrong = Some((Typed::Name, why));
            return;
        }
        let there = self
            .session
            .layout()
            .input(input)
            .is_some_and(|i| i.sources.iter().any(|s| matches!(&s.from, From::Vban(there) if *there == stream)));
        if !there {
            self.toggle_stream(input, stream);
        }
        (self.vban.name, self.vban.from, self.vban.wrong) = Default::default();
    }

    fn stream_row(&self, input: usize, stream: &VbanStream, format: &str, cx: &mut Context<Self>) -> AnyElement {
        let has = |sources: &[SourcePlace]| sources.iter().any(|s| matches!(&s.from, From::Vban(x) if x == stream));
        let inputs: Vec<_> = self.layout.inputs.iter().filter(|i| has(&i.sources)).collect();
        let chosen = inputs.iter().any(|i| i.index == input);
        let names: Vec<_> = inputs.iter().map(|i| i.name.as_str()).collect();
        let within = if names.is_empty() { String::new() } else { format!("In {}", names.join(", ")) };
        let about = format!("From {}. {format}", stream.address);
        let (id, label) = (format!("vban-stream-{}", stream.name), format!("{}. {about}. {within}", stream.name));
        let wanted = stream.clone();
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.toggle_stream(input, wanted.clone());
            cx.notify();
        };
        let above = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().truncate().child(stream.name.clone()))
            .child(text(11., SECONDARY).flex_none().max_w(px(140.)).truncate().child(within));
        self.pressable(id, Role::MenuItemCheckBox, label, press, cx)
            .aria_toggled(if chosen { Toggled::True } else { Toggled::False })
            .flex_none()
            .h(px(42.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(5.))
            .hover(|s| s.bg(rgb(HIGHLIGHT)))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .child(div().size(px(10.)).flex_none().children(chosen.then(|| icon(10., TEXT, TICK))))
            .child(div().flex_1().min_w_0().child(above).child(text(11., SECONDARY).pt(px(1.)).truncate().child(about)))
            .into_any_element()
    }

    pub fn streams_panel(&self, input: usize, name: &str, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let Vban { problem, arriving } = &self.vban.known;
        let top = match (problem, &arriving[..]) {
            (Some(problem), _) => part().pt(px(0.)).child(Self::port_problem(problem)),
            (None, []) => {
                let here = self.vban.address.map_or_else(|| "of this computer".into(), |a| a.to_string());
                let port = self.layout.vban_port;
                let how = format!(
                    "In the program that sends, such as Voicemeeter, set the address {here} and the port {port}."
                );
                part().pt(px(0.)).child(state("Nothing is arriving", SOLOED.0, how))
            }
            (None, all) => {
                let rows: Vec<_> = all.iter().map(|(s, format)| self.stream_row(input, s, format, cx)).collect();
                let rows = div().id("vban-streams").max_h(px(210.)).overflow_y_scroll().px(px(5.)).children(rows);
                div().pb(px(8.)).child(text(11., SECONDARY).px(px(15.)).pb(px(5.)).child("Arriving now")).child(rows)
            }
        };
        let hint = if arriving.is_empty() { "Or add it before it arrives" } else { "Or one that isn't arriving yet" };
        let add = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.add_typed_stream(input);
            cx.notify();
        };
        let add = self.pressable("vban-add".into(), Role::Button, "Add the stream".into(), add, cx);
        let add = small(add, "Add").h(px(26.)).flex_1().justify_center();
        let typed = part()
            .child(text(11., SECONDARY).pb(px(6.)).child(hint))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(self.vban_field(Typed::Name, 120., cx))
                    .child(self.vban_field(Typed::From, 124., cx))
                    .child(add),
            )
            .children(self.vban_wrong(|w| matches!(w, Typed::Name | Typed::From)));
        let content = div().w(px(WIDTH - 2.)).child(top).child(line()).child(typed).child(line());
        let content = content.child(self.port_part(self.vban.address, cx)).into_any_element();
        self.channel_frame("vban", format!("VBAN stream for {name}"), focus, None, vec![content], cx)
    }

    // one that plays

    pub fn drag_delay(&self, source: usize, position: f32) {
        // it's always one that's possible
        let _ = self.session.set_delay(source, delay_at(position));
    }
    fn nudge_delay(&mut self, source: usize, by: i32, cx: &mut Context<Self>) {
        self.touch_key();
        let layout = self.session.layout();
        let place = layout.inputs.iter().flat_map(|i| &i.sources).find(|s| s.index == source);
        if let Some(place) = place {
            let delay = place.delay.saturating_add_signed(by).clamp(SHORTEST, LONGEST);
            let _ = self.session.set_delay(source, delay);
            cx.notify();
        }
    }

    fn delay_slider(&self, source: usize, delay: u32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let path = INNER - KNOB_WIDTH;
        let at = position(delay);
        let (more, less) = (cx.entity().downgrade(), cx.entity().downgrade());
        div()
            .id("vban-delay")
            .debug_selector(|| "vban-delay".into())
            .role(Role::Slider)
            .aria_label("Delay in milliseconds")
            .aria_numeric_value(delay as f64)
            .aria_min_numeric_value(SHORTEST as f64)
            .aria_max_numeric_value(LONGEST as f64)
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = more.update(cx, |this, cx| this.nudge_delay(source, 5, cx));
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = less.update(cx, |this, cx| this.nudge_delay(source, -5, cx));
            })
            .focusable()
            .tab_stop(true)
            .relative()
            .flex_none()
            .w(px(INNER))
            .h(px(16.))
            .rounded(px(4.))
            .cursor_pointer()
            .focus_visible(|s| s.bg(rgb(BUTTON)))
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| match e.keystroke.key.as_str() {
                "right" => this.nudge_delay(source, 5, cx),
                "left" => this.nudge_delay(source, -5, cx),
                _ => {}
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.hold(Held::Delay(source), e.position, [at, 0.0], [path, f32::INFINITY]);
                    cx.notify();
                }),
            )
            .child(bar(6., 0., INNER, 4., TRACK))
            .child(bar(6., 0., path * at + KNOB_WIDTH / 2.0, 4., SECONDARY))
            .child(bar(2., path * at, KNOB_WIDTH, KNOB_WIDTH, KNOB))
    }

    pub fn stream_panel(&self, source: usize, focus: &FocusHandle, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (input, place, stream) = self.stream_place(source)?;
        let title = format!("{} over VBAN", stream.name);
        let known = self.vban.sources.iter().find(|(s, _)| *s == source).map(|(_, known)| known);
        let problem = self.status.sources[source].problem.as_deref();
        if let Some(problem) = problem.filter(|p| p.starts_with("port ")) {
            let top = part().pt(px(0.)).child(Self::port_problem(problem));
            let content = div().w(px(WIDTH - 2.)).child(top).child(line()).child(self.port_part(None, cx));
            return Some(self.channel_frame("vban", title, focus, None, vec![content.into_any_element()], cx));
        }
        let head = match (problem, known.and_then(|k| k.format.clone())) {
            (Some(problem), Some(format)) if !problem.starts_with("nothing") => {
                state(capital(problem), PROBLEM, format!("From {}. {format}", stream.address))
            }
            (_, Some(format)) => state(format!("Playing from {}", stream.address), TEXT, format),
            _ => state("Nothing arriving", SOLOED.0, format!("Waiting for it from {}", stream.address)),
        };
        let row = |name: &'static str, value: String| {
            let row = div().h(px(18.)).flex().items_center().justify_between();
            row.child(text(11., SECONDARY).child(name)).child(text(11., TEXT).child(value))
        };
        let lost = match known.map_or(0, |k| k.lost) {
            0 => "Nothing".into(),
            1 => "1 packet".into(),
            n => format!("{n} packets"),
        };
        let hint = "Less for a cable, more for Wi-Fi. If sound breaks up, use more.";
        let top = part()
            .pt(px(0.))
            .child(head)
            .child(div().pt(px(18.)).child(row("Delay", format!("{} ms", place.delay))))
            .child(self.delay_slider(source, place.delay, cx))
            .child(text(11., SECONDARY).pt(px(6.)).pb(px(9.)).child(hint))
            .child(row("Lost in the last minute", lost));
        let another = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(List::Streams(input), window, cx);
        };
        let another = self.pressable("vban-another".into(), Role::Button, "Another stream".into(), another, cx);
        let remove = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.session.remove_source(source);
            this.close_menu(window, cx);
        };
        let remove = self.pressable("vban-remove".into(), Role::Button, format!("Remove {}", stream.name), remove, cx);
        let buttons = part().flex().justify_between();
        let buttons = buttons.child(small(another, "Another stream")).child(small(remove, "Remove"));
        let content = div().w(px(WIDTH - 2.)).child(top).child(line()).child(buttons).into_any_element();
        Some(self.channel_frame("vban", title, focus, None, vec![content], cx))
    }

    // sending

    /// Sends a bus, or stops that. The places are kept.
    pub fn send_vban(&mut self, bus: usize, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = self.change_sent(bus, |sent| sent.on = on).err();
        if on {
            self.open_menu(List::Sent(bus), window, cx);
        }
    }
    /// Begins with a place without an address if there are none.
    pub fn first_place(&mut self, bus: usize) {
        if self.session.layout().bus(bus).is_some_and(|b| b.vban.places.is_empty()) {
            self.new_place(bus);
        }
    }
    fn new_place(&mut self, bus: usize) {
        let layout = self.session.layout();
        let name = layout.bus(bus).map(|b| stream_name(&b.name)).unwrap_or_default();
        self.vban.new = Some(Place { address: Ipv4Addr::UNSPECIFIED, port: Place::PORT, name, bits: 16 });
    }

    fn place_part(&self, bus: usize, n: usize, place: &Place, cx: &mut Context<Self>) -> Div {
        let label = |name: &'static str, width: f32| text(11., SECONDARY).flex_none().w(px(width)).child(name);
        let bits = |bits: u32, cx: &mut Context<Self>| {
            let on = place.bits == bits;
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.problem = this.change_place(bus, n, |p| p.bits = bits).err();
                cx.notify();
            };
            self.pressable(format!("vban-bits-{n}-{bits}"), Role::RadioButton, format!("{bits} bit"), press, cx)
                .aria_toggled(if on { Toggled::True } else { Toggled::False })
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(if on { LIT.0 } else { WINDOW }))
                .focus_visible(|s| s.border_color(rgb(PHYSICAL.0)))
                .when(on, |s| s.bg(rgb(LIT.0)).font_weight(gpui::FontWeight::MEDIUM))
                .text_size(px(11.))
                .text_color(rgb(if on { LIT.1 } else { SECONDARY }))
                .child(format!("{bits} bit"))
        };
        let format = div()
            .flex_1()
            .h(px(26.))
            .p(px(1.))
            .flex()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .bg(rgb(WINDOW))
            .child(bits(16, cx))
            .child(bits(24, cx));
        let remove = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            let there = this.session.layout().bus(bus).is_some_and(|b| n < b.vban.places.len());
            if there {
                this.problem = this.change_sent(bus, |sent| drop(sent.places.remove(n))).err();
            } else {
                this.vban.new = None;
            }
            this.vban.wrong = None;
            // what was pressed is gone
            if let Some(menu) = &this.menu {
                window.focus(&menu.focus.clone(), cx);
            }
            cx.notify();
        };
        let remove = self.pressable(format!("vban-remove-{n}"), Role::Button, "Remove this place".into(), remove, cx);
        let is_here = move |w: Typed| {
            [Typed::PlaceAddress(bus, n), Typed::PlacePort(bus, n), Typed::PlaceName(bus, n)].contains(&w)
        };
        let labels = div().flex().gap(px(8.)).pb(px(4.));
        let labels = labels.child(label("Address", 144.)).child(label("Port", 60.)).child(label("Format", 100.));
        let fields = div().flex().gap(px(8.));
        let fields = fields
            .child(self.vban_field(Typed::PlaceAddress(bus, n), 144., cx))
            .child(self.vban_field(Typed::PlacePort(bus, n), 60., cx))
            .child(format);
        let below = div().flex().items_center().justify_between();
        let below = below.child(self.vban_field(Typed::PlaceName(bus, n), 212., cx)).child(small(remove, "Remove"));
        part()
            .child(labels)
            .child(fields)
            .child(label("Stream name", 212.).pt(px(10.)).pb(px(4.)))
            .child(below)
            .children(self.vban_wrong(is_here))
    }

    pub fn sent_panel(
        &self,
        bus: usize,
        name: &str,
        focus: &FocusHandle,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let place = self.layout.bus(bus)?;
        let places = &place.vban.places;
        let problem = self.vban.problems.iter().find(|(b, _)| *b == bus).map(|(_, why)| why.clone());
        let what = if place.channels <= 2 { "Stereo".into() } else { format!("{} channels", place.channels) };
        let about = format!("{what}, after the fader and limiter");
        let head = match (problem, places.len()) {
            (Some(problem), _) => state(problem, PROBLEM, about),
            (_, 0) => state("Not sent yet", SOLOED.0, "Type the address of the computer that should get it."),
            (_, 1) => state("Sending to 1 place", TEXT, about),
            (_, n) => state(format!("Sending to {n} places"), TEXT, about),
        };
        let mut parts = vec![];
        for (n, place) in places.iter().chain(&self.vban.new).enumerate() {
            parts.extend([line().into_any_element(), self.place_part(bus, n, place, cx).into_any_element()]);
        }
        let more = self.vban.new.is_none() && places.len() < Sent::MOST;
        let add = more.then(|| {
            let add = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.new_place(bus);
                cx.notify();
            };
            let add = self
                .pressable("vban-place".into(), Role::Button, "Add a place".into(), add, cx)
                .h(px(18.))
                .flex()
                .items_center()
                .rounded(px(3.))
                .text_size(px(11.))
                .hover(|s| s.opacity(0.85))
                .focus_visible(|s| s.bg(rgb(BUTTON)))
                .child("+ Add a place");
            div().child(line()).child(part().flex().child(add))
        });
        let parts = div().id("vban-places").max_h(px(380.)).overflow_y_scroll().children(parts);
        let content = div().w(px(WIDTH - 2.)).child(part().pt(px(0.)).child(head)).child(parts).children(add);
        let title = format!("{name} over VBAN");
        Some(self.channel_frame("vban", title, focus, None, vec![content.into_any_element()], cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_delay_has_a_place_on_the_slider() {
        assert_eq!((delay_at(0.0), delay_at(1.0), delay_at(7.0)), (5, 200, 200));
        assert!((SHORTEST..=LONGEST).all(|d| delay_at(position(d)) == d));
        assert!((0.25..0.32).contains(&position(20)));
    }
}

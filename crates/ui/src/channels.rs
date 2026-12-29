//! Which channels go where: the grid of each route, and the channels of a device. From the design (FigCraft, "Channels
//! and ASIO").

use crate::effects::CROSS;
use crate::look::*;
use crate::mixer::{End, Fader, Held, List, Mixer, position, route_position};
use crate::plugins::line;
use crate::strips::icon;
use busmix_io::engine::{Cell, Matrix};
use busmix_io::{From, Goes, SlotStatus, Strip};
use gpui::{
    AccessibleAction, AnyElement, Background, ClickEvent, Context, Div, FocusHandle, KeyDownEvent, MouseButton,
    MouseDownEvent, Role, SharedString, Stateful, Toggled, Window, anchored, deferred, div, linear_color_stop,
    linear_gradient, prelude::*, px, rgb,
};

/// A crossing's width, which is also the length of its volume
pub const CELL: f32 = 40.0;
/// From one to the next
const STEP: (f32, f32) = (CELL + 4.0, 28.0);
/// What's beside the crossings
const SIDE: f32 = 58.0;

/// Such as `3-4`, `1` or `1-2, 5`.
fn names(channels: &[usize]) -> String {
    let runs = channels.chunk_by(|a, b| *b == a + 1).map(|run| match run {
        [first, .., last] => format!("{first}-{last}"),
        _ => run[0].to_string(),
    });
    runs.collect::<Vec<_>>().join(", ")
}

/// What can be chosen of a device with so many channels, for a strip with so many: as many together first.
fn offers(device: usize, strip: usize) -> Vec<(&'static str, Vec<Vec<usize>>)> {
    let together = |n: usize| -> Vec<Vec<usize>> {
        (1..=device)
            .step_by(n)
            .filter(|first| first + n - 1 <= device)
            .map(|first| (first..first + n).collect())
            .collect()
    };
    let title = match strip {
        4 => "Four",
        6 => "Six",
        8 => "Eight",
        _ => "",
    };
    let mut offers = vec![];
    if strip > 2 {
        offers.push((title, together(strip)));
    }
    offers.push(("Two", together(2)));
    offers.push(("One, for both sides", together(1)));
    offers.retain(|(_, all)| !all.is_empty());
    offers
}

fn small(text: &'static str) -> Div {
    div().flex_none().text_size(px(11.)).text_color(rgb(SECONDARY)).child(text)
}

impl Mixer {
    /// The buses a strip goes to, and the one whose grid is shown even if it doesn't.
    fn matrix_buses(&self, from: Fader) -> Vec<(usize, String, bool)> {
        let controls = self.controls();
        let all = [true, false].into_iter().flat_map(|physical| {
            self.layout.buses.iter().filter(move |b| b.goes.is_physical() == physical).map(move |b| (b, physical))
        });
        let shown = |b: usize| from.routed(controls, b) || self.matrix_to == Some(b);
        all.filter(|(b, _)| Fader::Bus(b.index) != from && shown(b.index))
            .map(|(b, physical)| (b.index, b.name.clone(), physical))
            .collect()
    }
    /// The one whose grid is shown
    fn matrix_bus(&self, from: Fader) -> Option<usize> {
        let buses = self.matrix_buses(from);
        let chosen = buses.iter().find(|b| Some(b.0) == self.matrix_to);
        chosen.or(buses.first()).map(|b| b.0)
    }

    pub fn matrix_button(&self, fader: Fader, name: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let controls = self.controls();
        let routes = fader.routes(controls);
        let changed = routes.is_some_and(|r| self.layout.buses.iter().any(|b| r.grid(b.index).is_some()));
        let label = format!("{name}: which channels go where{}", if changed { ", changed" } else { "" });
        let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.matrix_to = None;
            this.open_menu(List::Matrix(fader), window, cx)
        };
        self.panel_button(
            format!("matrix-{}", fader.key()),
            "Matrix",
            label,
            if changed { LIT } else { (BUTTON, SECONDARY) },
            press,
            cx,
        )
    }

    /// One that opens a panel. Three share the width of a strip.
    pub fn panel_button(
        &self,
        id: String,
        text: impl Into<SharedString>,
        label: String,
        (back, front): (u32, u32),
        press: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.pressable(id, Role::Button, label, press, cx)
            .flex_1()
            .min_w_0()
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(back))
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .hover(|s| s.opacity(0.85))
            .bg(rgb(back))
            .text_color(rgb(front))
            .text_size(px(11.))
            .child(text.into())
    }

    pub fn open_matrix(&mut self, from: Fader, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.matrix_to = Some(to);
        self.open_menu(List::Matrix(from), window, cx);
    }

    /// Changes a crossing.
    pub fn set_cell(&mut self, from: Fader, to: End, at: (usize, usize), cell: Cell) {
        let controls = self.session.controls();
        match (to, from) {
            (End::Bus(to), _) => {
                if let Some(strip) = from.strip() {
                    self.layout.set_cell(controls, strip, to, at, cell);
                }
            }
            (End::Device, Fader::Bus(bus)) => {
                self.layout.set_output_cell(controls, bus, &self.status.buses[bus].using, at, cell);
            }
            _ => {}
        }
    }
    pub fn cell(&self, from: Fader, to: End, (i, j): (usize, usize)) -> Cell {
        match (to, from) {
            (End::Bus(to), _) => {
                from.strip().map_or(Cell::default(), |s| self.layout.grid(self.controls(), s, to).cell(i, j))
            }
            (End::Device, Fader::Bus(bus)) => self.outputs(bus).cell(i, j),
            _ => Cell::default(),
        }
    }
    /// How a bus goes into its device.
    fn outputs(&self, bus: usize) -> Matrix {
        self.layout.matrix(self.controls(), bus, &self.status.buses[bus].using)
    }

    fn nudge_cell(&mut self, from: Fader, to: End, at: (usize, usize), by: f32, cx: &mut Context<Self>) {
        let cell = self.cell(from, to, at);
        // it isn't turned off by that, but on if it gets louder, with the level it had
        if cell.on {
            self.set_cell(from, to, at, Cell { on: true, db: (cell.db + by).clamp(-59.0, 0.0) });
        } else if by > 0.0 {
            self.set_cell(from, to, at, Cell { on: true, ..cell });
        }
        cx.notify();
    }

    /// A crossing of a strip's channel with one of a bus: like a route's button.
    fn crossing(
        &self,
        from: Fader,
        to: End,
        at: (usize, usize),
        cell: Cell,
        (colour, front): (u32, u32),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let held = self.dragged
            && matches!(self.drag.as_ref().map(|d| d.held()), Some(Held::Cell(f, t, a, _)) if (f, t, a) == (from, to, at));
        let back: Background = match cell {
            Cell { on: false, .. } => rgb(0x1b1d21).into(),
            Cell { db, .. } if db < 0.0 => {
                let edge = route_position(db);
                linear_gradient(
                    90.,
                    linear_color_stop(rgb(colour), edge),
                    linear_color_stop(rgb(dimmed(colour)), edge + 0.001),
                )
            }
            _ => rgb(colour).into(),
        };
        let level = format!("{}", (cell.db * 10.0).round() / 10.0 + 0.0);
        let label = format!(
            "Channel {} to {}, {}",
            at.0 + 1,
            at.1 + 1,
            if cell.on { format!("{level} dB") } else { "off".into() }
        );
        let content = if cell.on {
            div().child(level).into_any_element()
        } else {
            div().size(px(3.)).rounded(px(1.5)).bg(rgb(0x5b606b)).into_any_element()
        };
        let id = format!("cell-{}-{}", at.0 + 1, at.1 + 1);
        let selector = id.clone();
        let (more, less) = (cx.entity().downgrade(), cx.entity().downgrade());
        div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .role(Role::Switch)
            .aria_label(label)
            .aria_toggled(if cell.on { Toggled::True } else { Toggled::False })
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = more.update(cx, |this, cx| this.nudge_cell(from, to, at, 1.0, cx));
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = less.update(cx, |this, cx| this.nudge_cell(from, to, at, -1.0, cx));
            })
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| match e.keystroke.key.as_str() {
                "right" => this.nudge_cell(from, to, at, 1.0, cx),
                "left" => this.nudge_cell(from, to, at, -1.0, cx),
                _ => {}
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    let cell = this.cell(from, to, at);
                    // one that's off is taken at the quiet end
                    let position = if cell.on { route_position(cell.db) } else { 0.0 };
                    this.dragged = false;
                    this.hold(Held::Cell(from, to, at, cell.db), e.position, [position; 2], [CELL, f32::INFINITY]);
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                if !(this.dragged && matches!(e, ClickEvent::Mouse(_))) {
                    let cell = this.cell(from, to, at);
                    this.set_cell(from, to, at, Cell { on: !cell.on, ..cell });
                    cx.notify();
                }
            }))
            .flex_none()
            .w(px(CELL))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(if held { rgb(TEXT).into() } else { gpui::transparent_black() })
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .when(!held, |d| d.hover(|s| s.opacity(0.85)))
            .bg(back)
            .text_color(rgb(front))
            .text_size(px(11.))
            .child(content)
    }

    /// The frame of a panel, with its name and a way to close it.
    pub fn channel_frame(
        &self,
        id: &'static str,
        title: String,
        focus: &FocusHandle,
        before: Option<AnyElement>,
        content: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cross = self
            .pressable(format!("{id}-close"), Role::Button, "Close".into(), Self::leave_menu, cx)
            .p(px(3.))
            .rounded(px(3.))
            .hover(|s| s.bg(rgb(HIGHLIGHT)))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .child(icon(9., SECONDARY, CROSS));
        let name = div().flex_1().min_w_0().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(title.clone());
        let head = div().flex_none().h(px(40.)).px(px(15.)).flex().items_center().gap(px(12.));
        let panel = div()
            .id(id)
            .role(Role::Dialog)
            .aria_label(title)
            .track_focus(focus)
            .tab_stop(true)
            .occlude()
            .flex()
            .flex_col()
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .shadow_lg()
            .bg(rgb(POPUP))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .child(head.child(name).children(before).child(cross))
            .children(content);
        deferred(anchored().snap_to_window_with_margin(px(8.)).child(panel)).with_priority(2).into_any_element()
    }

    /// The number of a row, and how loud that channel is.
    fn row_side(&self, from: Fader, i: usize) -> Div {
        let peak = self.meter(from)[i];
        let colour = METER[if peak <= -18.0 {
            0
        } else if peak <= -3.0 {
            1
        } else {
            2
        }];
        let level = div().w(px(16.)).h(px(4.)).rounded(px(1.)).bg(rgb(TRACK));
        let level = level.child(div().h_full().w(px(16. * position(peak))).rounded(px(1.)).bg(rgb(colour)));
        let number = div().text_size(px(11.)).w(px(13.)).flex().justify_end().child((i + 1).to_string());
        div().w(px(SIDE - 15.)).h(px(STEP.1)).flex_none().flex().items_center().gap(px(6.)).child(number).child(level)
    }

    pub fn matrix_panel(&self, from: Fader, name: &str, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let title = format!("Channels of {name}");
        let (Some(to), Some(routes)) = (self.matrix_bus(from), from.routes(self.controls())) else {
            let text = "It goes to no bus yet. Turn one on beside its fader first.";
            let text = div().px(px(15.)).pb(px(14.)).w(px(260.)).text_size(px(11.)).line_height(px(13.)).child(text);
            let content = vec![text.text_color(rgb(SECONDARY)).into_any_element()];
            return self.channel_frame("matrix", title, focus, None, content, cx);
        };
        let changed = routes.grid(to).is_some();
        let reset = self
            .pressable(
                "matrix-reset".into(),
                Role::Button,
                "Reset: each channel to the one with its number".into(),
                move |this, _, cx| {
                    from.routes(this.controls()).inspect(|r| r.set_grid(to, None));
                    cx.notify();
                },
                cx,
            )
            .flex_none()
            .rounded(px(3.))
            .text_size(px(11.))
            .text_color(rgb(if changed { TEXT } else { OFF }))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .child("Reset");
        let buses = self.matrix_buses(from);
        let tabs = buses.iter().map(|(bus, name, physical)| {
            let (bus, chosen) = (*bus, *bus == to);
            let (colour, front) = if *physical { PHYSICAL } else { VIRTUAL };
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.matrix_to = Some(bus);
                cx.notify();
            };
            self.pressable(format!("matrix-to-{bus}"), Role::RadioButton, format!("To {name}"), press, cx)
                .aria_toggled(if chosen { Toggled::True } else { Toggled::False })
                .flex_none()
                .max_w(px(140.))
                .h(px(22.))
                .px(px(9.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(|s| s.border_color(rgb(TEXT)))
                .bg(rgb(if chosen { colour } else { 0x22252a }))
                .text_color(rgb(if chosen { front } else { SECONDARY }))
                .text_size(px(11.))
                .child(div().min_w_0().truncate().child(name.clone()))
        });
        let tabs: Vec<_> = tabs.collect();
        let bus = buses.iter().find(|b| b.0 == to);
        let colours = if bus.is_some_and(|b| b.2) { PHYSICAL } else { VIRTUAL };
        let rows = from.strip().map_or(2, |s| self.layout.channels(s));
        let columns = self.layout.channels(Strip::Bus(to));
        let now = from.strip().map_or(Default::default(), |s| self.layout.grid(self.controls(), s, to));
        let number = |n: usize| div().text_size(px(11.)).child(n.to_string());
        let heads = (1..=columns).map(|n| number(n).w(px(CELL)).flex().justify_center());
        let lines: Vec<_> = (0..rows)
            .map(|i| {
                let side = self.row_side(from, i);
                let cells: Vec<_> = (0..columns)
                    .map(|j| self.crossing(from, End::Bus(to), (i, j), now.cell(i, j), colours, cx).into_any_element())
                    .collect();
                div().h(px(STEP.1)).flex().items_center().child(side).child(div().flex().gap(px(4.)).children(cells))
            })
            .collect();
        let bus = bus.map_or(String::new(), |b| b.1.clone());
        let width = (SIDE + columns as f32 * STEP.0 + 12.).max(200.);
        let content = vec![
            div()
                .px(px(15.))
                .pb(px(12.))
                .max_w(px(width.max(360.)))
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .children(tabs)
                .into_any_element(),
            div()
                .pl(px(15.))
                .pr(px(11.))
                .pb(px(10.))
                .child(
                    div()
                        .pl(px(SIDE - 15.))
                        .h(px(16.))
                        .truncate()
                        .text_size(px(10.))
                        .text_color(rgb(SECONDARY))
                        .child(format!("Channels of {bus}")),
                )
                .child(div().pl(px(SIDE - 15.)).h(px(18.)).flex().gap(px(4.)).children(heads))
                .children(lines)
                .into_any_element(),
        ];
        self.channel_frame("matrix", title, focus, Some(reset.into_any_element()), content, cx)
    }

    /// The status of what has a device, if it's one whose channels can be chosen.
    fn device_of(&self, fader: Fader) -> Option<(&SlotStatus, usize, &[usize])> {
        match fader {
            Fader::Source(source) => {
                let input = self.layout.inputs.iter().find(|i| i.sources.iter().any(|s| s.index == source))?;
                let place = input.sources.iter().find(|s| s.index == source)?;
                let device = matches!(place.from, From::Device(_));
                device.then(|| (&self.status.sources[source], input.channels, place.channels.as_slice()))
            }
            Fader::Bus(b) => {
                let bus = self.layout.bus(b)?;
                let device = matches!(bus.goes, Goes::Device(_));
                device.then(|| (&self.status.buses[b], bus.channels, bus.outputs.as_slice()))
            }
            Fader::Send(strip) | Fader::Return(strip) => {
                let (place, slot) = (self.layout.detour(strip)?, self.end_status(fader)?);
                let channels = if matches!(fader, Fader::Send(_)) { &place.outputs } else { &place.inputs };
                (!place.daw).then_some((slot, 2, channels.as_slice()))
            }
            Fader::Input(_) => None,
        }
    }

    /// The channels in use of a device, beside its name. Not if there's nothing to choose.
    pub fn channel_chip(&self, fader: Fader, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (slot, _, chosen) = self.device_of(fader)?;
        let crossed = match fader {
            Fader::Bus(b) => {
                self.controls().buses[b].outputs.get().map(|m| m.channels().iter().map(|c| c + 1).collect())
            }
            _ => None,
        };
        let using: Vec<usize> =
            crossed.clone().unwrap_or_else(|| if chosen.is_empty() { slot.using.clone() } else { chosen.into() });
        if crossed.is_none() && (using.is_empty() || (chosen.is_empty() && slot.channels < 2)) {
            return None;
        }
        let text = if using.is_empty() { "none".into() } else { names(&using) };
        let label = format!("Channels {text} of {}: choose others", slot.name);
        let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(List::Channels(fader), window, cx)
        };
        // on a panel it's lighter, as on a strip
        let (back, over) = match fader {
            Fader::Send(_) | Fader::Return(_) => (HIGHLIGHT, POPUP_BORDER),
            _ => (BUTTON, HIGHLIGHT),
        };
        let chip = self
            .pressable(format!("channels-{}", fader.key()), Role::Button, label, press, cx)
            .flex_none()
            .max_w(px(90.))
            .h(px(19.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .bg(rgb(back))
            .hover(|s| s.bg(rgb(over)))
            .focus_visible(|s| s.bg(rgb(over)))
            .text_size(px(11.))
            .text_color(rgb(TEXT))
            .child(div().min_w_0().truncate().child(text));
        Some(chip.into_any_element())
    }

    pub fn channel_panel(&self, fader: Fader, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let Some((slot, width, chosen)) = self.device_of(fader) else { return div().into_any_element() };
        if let Fader::Bus(bus) = fader
            && slot.channels > 0
        {
            return self.output_panel(bus, focus, cx);
        }
        let what = if matches!(fader, Fader::Bus(_) | Fader::Send(_)) { "Outputs" } else { "Inputs" };
        let using = if chosen.is_empty() { slot.using.clone() } else { chosen.to_vec() };
        let mut content = vec![];
        let offers = offers(slot.channels, width);
        if offers.is_empty() {
            let text = small("It isn't connected now.").px(px(15.)).pb(px(14.)).w(px(300.));
            content.push(text.into_any_element());
        }
        let mut rows = div().id("channel-rows").w(px(300.)).max_h(px(340.)).overflow_y_scroll().px(px(11.)).pb(px(12.));
        for (title, all) in offers {
            let chips = all.into_iter().map(|channels| {
                let (text, on) = (names(&channels), channels == using);
                let label = format!("{what} {text}");
                let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    this.problem = match fader {
                        Fader::Source(s) => this.session.set_source_channels(s, &channels),
                        Fader::Bus(b) => this.session.set_bus_outputs(b, &channels),
                        Fader::Send(_) | Fader::Return(_) => this.set_end_channels(fader, &channels),
                        Fader::Input(_) => Ok(()),
                    }
                    .err();
                    cx.notify();
                };
                self.pressable(format!("channel-{text}"), Role::RadioButton, label, press, cx)
                    .aria_toggled(if on { Toggled::True } else { Toggled::False })
                    .min_w(px(31.))
                    .px(px(if title.starts_with("One") { 4. } else { 20. }))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus_visible(|s| s.border_color(rgb(TEXT)))
                    .bg(rgb(if on { LIT.0 } else { HIGHLIGHT }))
                    .text_color(rgb(if on { LIT.1 } else { TEXT }))
                    .text_size(px(11.))
                    .child(text)
            });
            let chips: Vec<_> = chips.collect();
            rows = rows
                .child(small(title).h(px(16.)))
                .child(div().pb(px(10.)).flex().flex_wrap().gap(px(4.)).children(chips));
        }
        if content.is_empty() {
            content.push(rows.into_any_element());
        }
        if let Some(problem) = slot.problem.clone().filter(|_| slot.channels > 0) {
            let text = div().max_w(px(300.)).px(px(15.)).py(px(8.)).text_size(px(11.)).text_color(rgb(PROBLEM));
            content.extend([line().into_any_element(), text.child(problem).into_any_element()]);
        }
        self.channel_frame("channels", format!("{what} of {}", slot.name), focus, None, content, cx)
    }

    /// The matrix of a bus on the way to its device, below buttons for what's usual.
    fn output_panel(&self, bus: usize, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let from = Fader::Bus(bus);
        let slot = &self.status.buses[bus];
        let (rows, columns) = (self.layout.channels(Strip::Bus(bus)), slot.channels);
        let now = self.outputs(bus);
        let place = self.layout.bus(bus).map(|b| b.outputs.clone()).unwrap_or_default();
        let changed = !place.is_empty() || self.controls().buses[bus].outputs.get().is_some();
        let choose = move |channels: Vec<usize>| {
            move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.problem = this.session.set_bus_outputs(bus, &channels).err();
                this.layout = this.session.layout();
                cx.notify();
            }
        };
        let reset = self
            .pressable("outputs-reset".into(), Role::Button, "Reset: the usual outputs".into(), choose(vec![]), cx)
            .flex_none()
            .rounded(px(3.))
            .text_size(px(11.))
            .text_color(rgb(if changed { TEXT } else { OFF }))
            .focus_visible(|s| s.bg(rgb(HIGHLIGHT)))
            .child("Reset");
        let wide = SIDE + columns.min(8) as f32 * STEP.0 + 12.;
        let together: Vec<Vec<usize>> = (1..=columns)
            .step_by(rows)
            .filter(|first| first + rows - 1 <= columns)
            .map(|first| (first..first + rows).collect())
            .collect();
        let chips = together.into_iter().map(|channels| {
            let text = names(&channels);
            let usual = Matrix::usual(rows, &channels.iter().map(|c| c - 1).collect::<Vec<_>>());
            let on = usual.sounds_like(&now);
            self.pressable(
                format!("outputs-{text}"),
                Role::RadioButton,
                format!("Outputs {text}"),
                choose(channels),
                cx,
            )
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .flex_none()
            .min_w(px(46.))
            .h(px(24.))
            .px(px(6.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .bg(rgb(if on { LIT.0 } else { HIGHLIGHT }))
            .text_color(rgb(if on { LIT.1 } else { TEXT }))
            .text_size(px(11.))
            .child(text)
        });
        let chips: Vec<_> = chips.collect();
        let number =
            |n: usize| div().flex_none().w(px(CELL)).flex().justify_center().text_size(px(11.)).child(n.to_string());
        let heads = div().h(px(18.)).flex().gap(px(4.)).children((1..=columns).map(number));
        let lines: Vec<_> = (0..rows)
            .map(|i| {
                let cells: Vec<_> = (0..columns)
                    .map(|j| self.crossing(from, End::Device, (i, j), now.cell(i, j), PHYSICAL, cx).into_any_element())
                    .collect();
                div().h(px(STEP.1)).flex().items_center().gap(px(4.)).children(cells)
            })
            .collect();
        let title = small("Outputs").text_size(px(10.)).h(px(16.)).pl(px(SIDE - 15.));
        // the numbers of the bus stay where they are
        let sides = div().flex_none().pt(px(18.)).children((0..rows).map(|i| self.row_side(from, i)));
        let grid = div()
            .id("outputs-grid")
            .flex_none()
            .w(px(columns.min(8) as f32 * STEP.0 - 4.))
            .overflow_x_scroll()
            .track_scroll(&self.outputs_scroll);
        let grid = grid.child(div().w(px(columns as f32 * STEP.0 - 4.)).children([heads]).children(lines));
        let bar = (columns > 8).then(|| {
            let (seen, all) = (8. * STEP.0 - 4., columns as f32 * STEP.0 - 4.);
            let at = (-f32::from(self.outputs_scroll.offset().x) / (all - seen)).clamp(0., 1.);
            let length = seen * seen / all;
            let bar = div().ml(px(at * (seen - length))).w(px(length)).h(px(3.)).rounded(px(1.5)).bg(rgb(0x5b606b));
            div().pl(px(SIDE - 15.)).pt(px(5.)).child(bar)
        });
        let mut content = vec![
            div()
                .px(px(15.))
                .pb(px(12.))
                .w(px(wide.max(300.)))
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .children(chips)
                .into_any_element(),
            div()
                .pl(px(15.))
                .pr(px(11.))
                .pb(px(10.))
                .w(px(wide.max(300.)))
                .child(title)
                .child(div().flex().child(sides).child(grid))
                .children(bar)
                .into_any_element(),
        ];
        if let Some(problem) = &slot.problem {
            let text =
                div().max_w(px(wide.max(300.))).px(px(15.)).py(px(8.)).text_size(px(11.)).text_color(rgb(PROBLEM));
            content.extend([line().into_any_element(), text.child(problem.clone()).into_any_element()]);
        }
        self.channel_frame(
            "channels",
            format!("Outputs of {}", slot.name),
            focus,
            Some(reset.into_any_element()),
            content,
            cx,
        )
    }

    /// How many channels a strip has, in its menu.
    pub fn channel_row(&self, fader: Fader, now: usize, cx: &mut Context<Self>) -> AnyElement {
        let parts = [2, 4, 6, 8].map(|n| {
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                if let Some(strip) = fader.strip() {
                    this.problem = this.session.set_channels(strip, n).err();
                }
                cx.notify();
            };
            self.pressable(format!("width-{n}"), Role::RadioButton, format!("{n} channels"), press, cx)
                .aria_toggled(if n == now { Toggled::True } else { Toggled::False })
                .w(px(30.))
                .h(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(|s| s.border_color(rgb(TEXT)))
                .when(n == now, |d| d.bg(rgb(LIT.0)).text_color(rgb(LIT.1)).font_weight(gpui::FontWeight::SEMIBOLD))
                .text_size(px(11.))
                .child(n.to_string())
        });
        let parts = div()
            .flex_none()
            .flex()
            .gap(px(1.))
            .p(px(1.))
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(POPUP_BORDER))
            .bg(rgb(WINDOW))
            .children(parts);
        let row = div().flex_none().h(px(32.)).pl(px(28.)).pr(px(8.)).flex().items_center().justify_between();
        row.child("Channels").child(parts).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_are_offered_and_named() {
        let texts = |device, strip| -> Vec<(&str, Vec<String>)> {
            offers(device, strip).into_iter().map(|(t, all)| (t, all.iter().map(|c| names(c)).collect())).collect()
        };
        assert_eq!(
            texts(2, 2),
            [("Two", vec!["1-2".to_owned()]), ("One, for both sides", vec!["1".into(), "2".into()])]
        );
        let wide = texts(10, 4);
        assert_eq!(wide[0], ("Four", vec!["1-4".into(), "5-8".into()]));
        assert_eq!((wide[1].1.len(), wide[2].1.len()), (5, 10));
        assert_eq!(texts(1, 8), [("One, for both sides", vec!["1".into()])]);
        assert!(texts(0, 2).is_empty());
        assert_eq!((names(&[1, 2, 5, 6]), names(&[3, 4, 7])), ("1-2, 5-6".into(), "3-4, 7".to_owned()));
        assert_eq!((names(&[2, 5]), names(&[2, 1]), names(&[])), ("2, 5".into(), "2, 1".into(), String::new()));
    }
}

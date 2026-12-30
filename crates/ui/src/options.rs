//! What a strip does to the sound: its button, the badges that say what's in use, and the tabs of the panels, from the
//! design (FigCraft, "Simpler strips").

use crate::effects::Effect;
use crate::look::*;
use crate::mixer::{Fader, List, Mixer};
use busmix_io::Strip;
use gpui::{AnyElement, Context, Div, Role, Toggled, Window, div, prelude::*, px, rgb};
use std::sync::atomic::Ordering::Relaxed;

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
        let on = routes.is_some_and(|r| self.layout.buses.iter().any(|b| r.grid(b.index).is_some()));
        let panel = List::Matrix(fader);
        uses.push(Use { id: "matrix", short: "Matrix", name: "Changed channels", panel, on, wrong: false });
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
        let label = format!("{name}: effects, insert, plugins, matrix and analyzer");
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
        // there's always room for two rows, so that the faders are all as long
        let badges = div().h(px(29.)).flex().flex_wrap().content_start().gap(px(3.)).children(badges);
        div().flex_none().flex().flex_col().gap(px(6.)).child(button).child(badges)
    }

    /// The tabs over a panel, with the one that it's in
    pub fn option_tabs(&self, strip: Strip, shown: List, cx: &mut Context<Self>) -> Div {
        let (uses, fader) = (self.uses(strip), fader(strip));
        let tabs = [
            ("effects", "Effects", List::Effects(strip)),
            ("insert", "Insert", List::Insert(strip)),
            ("plugins", "Plugins", List::Plugins(fader)),
            ("matrix", "Matrix", List::Matrix(fader)),
            ("analyzer", "Analyzer", List::Analyzer(strip)),
        ];
        let tabs = tabs.map(|(id, name, panel)| {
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
        div().flex_none().h(px(26.)).flex().gap(px(20.)).border_b_1().border_color(rgb(LINE)).children(tabs)
    }
    /// The same, as the first thing under the title of a panel without a margin
    pub fn options_head(&self, strip: Strip, shown: List, cx: &mut Context<Self>) -> AnyElement {
        div().flex_none().px(px(15.)).pb(px(8.)).child(self.option_tabs(strip, shown, cx)).into_any_element()
    }
}

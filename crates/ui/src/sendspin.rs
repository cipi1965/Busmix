//! The panel of a strip that's a Sendspin device, from the design (FigCraft, "Sendspin").

use crate::effects::bar;
use crate::look::*;
use crate::mixer::{Fader, List, Mixer, position};
use crate::plugins::{line, small};
use busmix_io::engine::Level;
use busmix_io::{From, Sendspin, Strip, sendspin};
use gpui::{AnyElement, ClipboardItem, Context, Div, FocusHandle, Role, Window, div, prelude::*, px, rgb};

const WIDTH: f32 = 360.0;
/// What's between its margins
const INNER: f32 = 328.0;
const KNOB_WIDTH: f32 = 12.0;
const MONOSPACED: &str = if cfg!(windows) { "Consolas" } else { "Menlo" };

fn text(size: f32, colour: u32) -> Div {
    div().text_size(px(size)).text_color(rgb(colour))
}

/// What a server sends, such as "48 kHz, 16 bit, stereo"
fn format([rate, bits, channels]: [u32; 3]) -> String {
    let channels = if channels == 1 { "mono" } else { "stereo" };
    format!("{} kHz, {bits} bit, {channels}", rate as f32 / 1000.0)
}

impl Mixer {
    /// How a strip is doing as a Sendspin device, if it's one.
    fn sendspin(&self, strip: Strip) -> Option<&Sendspin> {
        self.sendspins.iter().find(|(s, _)| *s == strip).map(|(_, status)| status)
    }
    /// The source of an input that servers play to
    pub fn sendspin_source(&self, input: usize) -> Option<usize> {
        self.layout.input(input)?.sources.iter().find(|s| s.from == From::Sendspin).map(|s| s.index)
    }

    /// Opens the panel of a strip that has just become a device: it isn't paired yet.
    pub fn show_code(&mut self, strip: Strip, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.layout().sendspins().any(|(s, _)| s == strip) {
            self.open_menu(List::Sendspin(strip), window, cx);
        }
    }

    /// Who uses a strip, on the strip itself. It leads to the panel.
    pub fn sendspin_state(&self, strip: Strip, name: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let status = self.sendspin(strip)?;
        let (state, colour) = match status {
            Sendspin { problem: Some(problem), .. } => (problem.clone(), PROBLEM),
            Sendspin { paired, .. } if paired.is_empty() => ("Not paired".into(), SOLOED.0),
            Sendspin { server: Some(server), .. } => (server.clone(), SECONDARY),
            _ => ("Waiting for a server".into(), SECONDARY),
        };
        let (key, bus) = match strip {
            Strip::Input(i) => (format!("sendspin-input-{i}"), false),
            Strip::Bus(b) => (format!("sendspin-bus-{b}"), true),
        };
        let press = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(List::Sendspin(strip), window, cx)
        };
        let label = format!("{name} on Sendspin: {state}");
        let row = self
            .pressable(key, Role::Button, label, press, cx)
            .flex_none()
            .h(px(20.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(3.))
            .hover(|s| s.bg(rgb(BUTTON)))
            .focus_visible(|s| s.bg(rgb(BUTTON)));
        // an input's source already has that name
        let row = row.children(bus.then(|| div().flex_none().child("Sendspin")));
        let state = div().min_w_0().truncate().text_color(rgb(colour)).child(state);
        Some(row.child(state.when(bus, |s| s.ml_auto())).into_any_element())
    }

    /// How to pair a server
    fn pairing(&self, strip: Strip, name: &str, status: &Sendspin, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let what = if matches!(strip, Strip::Input(_)) { "the player " } else { "" };
        let how = format!("In Music Assistant, open {what}{name} and pair it with this code.");
        let state = match status.paired.is_empty() {
            true => text(13., SOLOED.0).child("Not paired yet"),
            false => text(13., TEXT).child("Pair another server"),
        };
        let code = status.code.clone();
        let copy = move |_: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
        };
        let copy = self
            .pressable("sendspin-copy".into(), Role::Button, "Copy the pairing code".into(), copy, cx)
            .flex_none()
            .w(px(68.))
            .h(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(LIT.0))
            .focus_visible(|s| s.border_color(rgb(PHYSICAL.0)))
            .hover(|s| s.opacity(0.85))
            .bg(rgb(LIT.0))
            .text_color(rgb(LIT.1))
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .child("Copy");
        let code = div()
            .flex_1()
            .min_w_0()
            .h(px(28.))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .bg(rgb(TRACK))
            .font_family(MONOSPACED)
            .text_size(px(12.))
            .child(div().min_w_0().truncate().child(status.code.clone()));
        let warning = "Keep it private: whoever has it can pair with this strip.";
        let new = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.with_sendspin(strip, |session, id| session.new_sendspin_code(id));
            cx.notify();
        };
        let label = "Make a new code. The old one can't be used any more".into();
        let new = small(self.pressable("sendspin-new".into(), Role::Button, label, new, cx), "New code");
        let with = match &status.paired[..] {
            [] => "Paired with nothing".to_owned(),
            all => format!("Paired with {}", all.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")),
        };
        let top = div()
            .px(px(15.))
            .pb(px(16.))
            .child(state.font_weight(gpui::FontWeight::MEDIUM))
            .child(text(11., SECONDARY).pt(px(6.)).line_height(px(13.)).child(how))
            .child(text(11., SECONDARY).pt(px(14.)).pb(px(4.)).child("Pairing code"))
            .child(div().flex().gap(px(8.)).child(code).child(copy))
            .child(text(11., SECONDARY).pt(px(9.)).child(warning));
        let foot = div().h(px(60.)).px(px(15.)).flex().items_center().gap(px(12.));
        let foot = foot.child(text(11., SECONDARY).flex_1().min_w_0().truncate().child(with)).child(new);
        vec![top.into_any_element(), line().into_any_element(), foot.into_any_element()]
    }

    /// The level of an input's source, which servers also set
    fn sendspin_volume(&self, input: usize, name: &str, server: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let source = Fader::Source(self.sendspin_source(input)?);
        let level = source.level(self.controls());
        let db = level.db();
        let value = if db > 0.05 { format!("100 %, {db:+.1} dB") } else { format!("{} %", sendspin::volume(level)) };
        let label = text(11., SECONDARY).min_w_0().truncate().child(format!("Volume, also set by {server}"));
        let above = div().h(px(18.)).flex().items_center().justify_between().gap(px(8.));
        let above = above.child(label).child(text(11., TEXT).flex_none().child(value));
        let peak = self.ends[0];
        // the loudest is drawn first, and what's below it over that
        let steps = [(Level::MAX_DB, METER[2]), (-3.0, METER[1]), (-18.0, METER[0])];
        let peaks =
            steps.map(|(most, colour)| bar(6., 0., INNER * position(peak.min(most)), 4., colour).rounded(px(2.)));
        let path = INNER - KNOB_WIDTH;
        let slider = self
            .slider(source, &format!("{name} Sendspin"), path, false, cx)
            .w(px(INNER))
            .h(px(16.))
            .child(bar(6., 0., INNER, 4., TRACK).rounded(px(2.)))
            .children(peaks)
            .child(bar(2., path * position(db), KNOB_WIDTH, KNOB_WIDTH, KNOB));
        Some(div().pt(px(14.)).child(above).child(slider).into_any_element())
    }

    fn with_sendspin(&self, strip: Strip, change: impl FnOnce(&busmix_io::Session, &str)) {
        if let Some((_, id)) = self.session.layout().sendspins().find(|(s, _)| *s == strip) {
            change(&self.session, id);
        }
    }

    pub fn sendspin_panel(&self, strip: Strip, name: &str, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let title = format!("{name} on Sendspin");
        let status = self.sendspin(strip).cloned().unwrap_or_default();
        let problem = status.problem.clone().map(|p| {
            let problem = text(11., PROBLEM).w(px(WIDTH - 2.)).px(px(15.)).pb(px(10.)).line_height(px(13.)).child(p);
            problem.into_any_element()
        });
        let mut content: Vec<_> = problem.into_iter().collect();
        if status.paired.is_empty() || self.pairing.is_some_and(|before| status.paired.len() <= before) {
            content.extend(self.pairing(strip, name, &status, cx));
            let content = div().w(px(WIDTH - 2.)).children(content);
            return self.channel_frame("sendspin", title, focus, None, vec![content.into_any_element()], cx);
        }
        let server = status.server.clone();
        let state = match (&server, strip) {
            (Some(server), Strip::Input(_)) if status.streaming => format!("Playing from {server}"),
            (Some(server), Strip::Bus(_)) if status.streaming => format!("{server} is listening"),
            (Some(server), _) => format!("Connected to {server}"),
            (None, _) => "Waiting for a server".into(),
        };
        let about = match strip {
            Strip::Input(_) if status.streaming => format!("{}. In step with the group.", format(status.format)),
            Strip::Input(_) => "Nothing is playing.".into(),
            Strip::Bus(_) => "Sent after the fader and limiter. Speakers play it later than Busmix does.".into(),
        };
        let volume = match strip {
            Strip::Input(i) => self.sendspin_volume(i, name, server.as_deref().unwrap_or("the server"), cx),
            Strip::Bus(_) => None,
        };
        let top = div()
            .px(px(15.))
            .pb(px(18.))
            .child(text(13., TEXT).truncate().font_weight(gpui::FontWeight::MEDIUM).child(state))
            .child(text(11., SECONDARY).pt(px(6.)).child(about))
            .children(volume);
        let paired = status.paired.iter().map(|p| {
            let server = p.server.clone();
            let forget = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.with_sendspin(strip, |session, id| session.forget_sendspin(id, &server));
                cx.notify();
            };
            let (id, label) = (format!("sendspin-forget-{}", p.server), format!("Forget {}", p.name));
            let forget = small(self.pressable(id, Role::Button, label, forget, cx), "Forget");
            let name = div().flex_1().min_w_0().truncate().child(p.name.clone());
            div().h(px(28.)).flex().items_center().gap(px(12.)).child(name).child(forget)
        });
        let paired: Vec<_> = paired.collect();
        let count = paired.len();
        let another = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.pairing = Some(count);
            cx.notify();
        };
        let another = self
            .pressable("sendspin-another".into(), Role::Button, "Pair another server".into(), another, cx)
            .h(px(18.))
            .flex()
            .items_center()
            .rounded(px(3.))
            .text_size(px(11.))
            .text_color(rgb(SECONDARY))
            .hover(|s| s.text_color(rgb(TEXT)))
            .focus_visible(|s| s.text_color(rgb(TEXT)).bg(rgb(BUTTON)))
            .child("Pair another server");
        let below = div()
            .px(px(15.))
            .pt(px(12.))
            .pb(px(13.))
            .child(text(11., SECONDARY).pb(px(1.)).child("Paired with"))
            // the device can have many, but a panel has to fit
            .child(div().id("sendspin-paired").max_h(px(140.)).overflow_y_scroll().children(paired))
            .child(div().pt(px(10.)).flex().child(another));
        content.extend([top.into_any_element(), line().into_any_element(), below.into_any_element()]);
        let content = div().w(px(WIDTH - 2.)).children(content);
        self.channel_frame("sendspin", title, focus, None, vec![content.into_any_element()], cx)
    }
}

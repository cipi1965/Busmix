//! How loud a strip is to people, and how loud it should be: a tab of its options, from the design (FigCraft, "Delay and
//! loudness").

use crate::analyzer::{paint_area, paint_line};
use crate::look::*;
use crate::mixer::Mixer;
use crate::options::EDGE;
use crate::recorder::clock;
use busmix_io::engine::{Loudness, Measured};
use busmix_io::{Measure, Strip};
use gpui::{
    AnyElement, App, Bounds, Context, Div, FontWeight, IntoElement, Pixels, Role, Stateful, Toggled, Window, canvas,
    div, prelude::*, px, relative, rgb,
};
use std::time::Duration;

/// The quietest on the graph, in LUFS. The loudest is 0.
const QUIETEST: f32 = -50.0;
/// The momentary loudness on it
const AREA: u32 = 0x1f4d3a;
/// The width of the numbers beside it
const NUMBERS: f32 = 288.0;
/// How far from the target is still fine, in LU
const NEAR: f32 = 1.0;
/// Where a true peak can be too loud for what's made of it, in dBTP
const PEAK: f32 = -1.0;
const NONE: &str = "–";

const TARGETS: [(Option<f32>, &str, &str); 5] = [
    (None, "Off", ""),
    (Some(-24.0), "-24", "Television in America (ATSC A/85)"),
    (Some(-23.0), "-23", "Television in Europe (EBU R 128)"),
    (Some(-16.0), "-16", "Podcasts"),
    (Some(-14.0), "-14", "Music streaming"),
];

/// What the open tab shows
#[derive(Default)]
pub struct Course {
    pub measured: Measured,
    /// Momentary and short-term
    pub last: Vec<[f32; 2]>,
}

#[cfg(feature = "pictures")]
impl Course {
    pub fn pretend(&mut self, picture: &str) {
        let now = Measured { momentary: Some(-21.2), short: Some(-21.4), ..Default::default() };
        let done = Measured {
            seconds: 2530.0,
            integrated: Some(-21.3),
            range: Some(7.3),
            peak: Some(-3.2),
            on: picture == "loudness",
            ..now
        };
        self.measured = if picture == "loudness-first" { now } else { done };
        if picture == "loudness-stopped" {
            self.measured.peak = Some(0.4);
        }
        let quiet = |i: f32| 14.0 * (-((i - 260.0) / 25.0).powi(2)).exp();
        let last = (0..Loudness::COURSE).map(|i| i as f32).map(|i| {
            let (slow, fast) = ((i / 37.0).sin() + (i / 61.0).sin(), (i / 3.1).sin() + (i / 1.7).sin());
            [-22.0 + slow + fast * 1.6 - quiet(i) * 1.1, -22.0 + slow - quiet(i - 6.0)]
        });
        self.last = last.collect();
    }
}

/// As it's shown, and without a minus for zero
fn round(value: f32) -> f32 {
    (value * 10.0).round() / 10.0 + 0.0
}
fn number(value: Option<f32>, unit: &str) -> Option<String> {
    value.map(|v| format!("{:.1} {unit}", round(v)))
}
/// How far that is from the target, and whether it's too far
fn compared(integrated: f32, target: f32) -> (String, bool) {
    let apart = round(round(integrated) - target);
    let text = match apart {
        0.0 => "As loud as the target".into(),
        more if more > 0.0 => format!("{more:.1} LU above the target"),
        less => format!("{:.1} LU below the target", -less),
    };
    (text, apart.abs() > NEAR)
}
fn up(lufs: f32) -> f32 {
    1.0 - lufs / QUIETEST
}

fn small(text: impl Into<gpui::SharedString>, colour: u32) -> Div {
    div().h(px(13.)).text_size(px(11.)).line_height(px(13.)).text_color(rgb(colour)).child(text.into())
}
fn value(name: &'static str, shown: Option<String>, colour: u32) -> Div {
    let colour = if shown.is_some() { colour } else { OFF };
    let text = div().mt(px(3.)).text_size(px(13.)).line_height(px(15.)).text_color(rgb(colour));
    let text = text.child(shown.unwrap_or_else(|| NONE.into()));
    div().flex_none().w(px(150.)).child(small(name, SECONDARY)).child(text)
}
fn pair(left: Div, right: Div) -> Div {
    div().h(px(31.)).flex().child(left).child(right)
}

impl Mixer {
    /// Reads what the open tab shows.
    pub fn update_loudness(&mut self, strip: Strip) {
        self.session.watch_loudness(strip);
        self.course = Course { measured: self.session.loudness(strip), last: self.session.loudness_course(strip) };
        #[cfg(feature = "pictures")]
        self.course.pretend(self.pretend_loudness);
    }

    fn loudness_button(
        &self,
        (id, text): (&str, &'static str),
        label: String,
        lit: bool,
        press: impl Fn(&mut Self) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            press(this);
            cx.notify();
        };
        self.pressable(format!("loudness-{id}"), Role::Button, label, press, cx)
            .flex_none()
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(|s| s.border_color(rgb(if lit { PHYSICAL.0 } else { TEXT })))
            .hover(|s| s.opacity(0.85))
            .bg(rgb(if lit { LIT.0 } else { HIGHLIGHT }))
            .text_color(rgb(if lit { LIT.1 } else { TEXT }))
            .text_size(px(11.))
            .child(text)
    }

    fn course(&self, target: Option<f32>) -> impl IntoElement + use<> {
        let line = |which: usize| -> Vec<f32> {
            let last = &self.course.last;
            // now is always at the right
            let before = std::iter::repeat_n(f32::NEG_INFINITY, Loudness::COURSE.saturating_sub(last.len()));
            before.chain(last.iter().map(|l| l[which])).map(up).collect()
        };
        let (momentary, short) = (line(0), line(1));
        let draw = move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
            paint_area(bounds, &momentary, 0.0, rgb(AREA), window);
            paint_line(bounds, &short, 2.0, rgb(METER[0]), window);
        };
        let at = |lufs: f32| relative(lufs / QUIETEST);
        let target = target.filter(|t| *t > QUIETEST);
        let levels = [-10.0, -20.0, -30.0, -40.0];
        let lines = levels.map(|l| div().absolute().top(at(l)).w_full().h(px(1.)).bg(rgb(POPUP)));
        let names = levels.map(|l| {
            // not where the line of the target is
            let above = target.is_some_and(|t| (-4.0..=0.0).contains(&(t - l)));
            let name = div().absolute().left(px(6.)).text_size(px(9.)).line_height(px(11.)).text_color(rgb(SECONDARY));
            name.top(at(l)).mt(px(if above { -14. } else { 4. })).child(format!("{l:.0}"))
        });
        let target = target.map(|t| {
            let tag = div()
                .absolute()
                .right(px(8.))
                .top(px(5.))
                .w(px(54.))
                .h(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .bg(rgb(SOLOED.0))
                .text_size(px(10.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(SOLOED.1))
                .child("Target");
            div().absolute().top(at(t)).w_full().h(px(1.)).bg(rgb(SOLOED.0)).child(tag)
        });
        div()
            .debug_selector(|| "loudness-course".into())
            .relative()
            .flex_1()
            .min_h_0()
            .rounded(px(6.))
            .overflow_hidden()
            .bg(rgb(TRACK))
            .children(lines)
            .child(canvas(|_, _, _| (), draw).absolute().size_full())
            .children(target)
            .children(names)
    }

    pub fn loudness_panel(&self, strip: Strip, cx: &mut Context<Self>) -> (Option<AnyElement>, AnyElement) {
        let now = self.course.measured;
        let started = now.on || now.seconds > 0.0;
        let target = strip.loudness(self.controls()).target();
        let choices = TARGETS.map(|(to, name, about)| {
            let here = target == to;
            let id = format!("target{}", if to.is_some() { name } else { "-off" });
            let set = move |this: &mut Self| strip.loudness(this.controls()).set_target(to);
            let label = if to.is_some() { format!("Target {name} LUFS, {about}") } else { "No target".into() };
            self.loudness_button((&id, name), label, here, set, cx)
                .role(Role::RadioButton)
                .aria_toggled(if here { Toggled::True } else { Toggled::False })
                .w(px(if to.is_some() { 44. } else { 40. }))
        });
        let about = match (target, TARGETS.iter().find(|(to, ..)| *to == target)) {
            (_, Some((_, _, about))) => (*about).into(),
            // from a controller or the setup
            (target, None) => number(target, "LUFS").unwrap_or_default(),
        };
        let choices = div()
            .h(px(24.))
            .flex()
            .items_center()
            .child(small("Target", SECONDARY).w(px(52.)))
            .child(div().flex().gap(px(4.)).children(choices));
        let length = clock(Duration::from_secs(now.seconds as u64));
        let integrated = if started { format!("Integrated, {length}") } else { "Integrated".into() };
        let (note, far) = match (now.integrated, target) {
            _ if !started => ("Start measures the whole programme".into(), false),
            (Some(integrated), Some(target)) => compared(integrated, target),
            _ => (String::new(), false),
        };
        let (large, colour) = number(now.integrated, "LUFS").map_or((NONE.into(), OFF), |text| (text, TEXT));
        let large = div()
            .mt(px(3.))
            .text_size(px(28.))
            .line_height(px(33.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(colour))
            .child(large);
        let loud = now.peak.is_some_and(|p| round(p) > PEAK);
        let measure = move |what: Measure| move |this: &mut Self| this.session.measure(strip, what);
        let buttons = if started {
            let first = if now.on {
                self.loudness_button(("stop", "Stop"), "Stop".into(), false, measure(Measure::Stop), cx)
            } else {
                self.loudness_button(("go-on", "Go on"), "Go on".into(), false, measure(Measure::GoOn), cx)
            };
            let over = measure(Measure::Start);
            let over = self.loudness_button(("start-over", "Start over"), "Start over".into(), false, over, cx);
            vec![first.w(px(140.)), over.w(px(140.))]
        } else {
            let start = measure(Measure::Start);
            vec![self.loudness_button(("start", "Start"), "Start".into(), true, start, cx).w_full()]
        };
        let numbers = div()
            .flex_none()
            .w(px(NUMBERS))
            .flex()
            .flex_col()
            .child(choices)
            .child(small(about, SECONDARY).mt(px(6.)).ml(px(52.)))
            .child(small(integrated, SECONDARY).mt(px(19.)))
            .child(large)
            .child(small(note, if far { SOLOED.0 } else { SECONDARY }).mt(px(5.)))
            .child(
                pair(
                    value("Short-term, 3 s", number(now.short, "LUFS"), TEXT),
                    value("Momentary, 0.4 s", number(now.momentary, "LUFS"), TEXT),
                )
                .mt(px(17.)),
            )
            .child(
                pair(
                    value("Range", number(now.range, "LU"), TEXT),
                    value("Highest true peak", number(now.peak, "dBTP"), if loud { PROBLEM } else { TEXT }),
                )
                .mt(px(15.)),
            )
            .child(div().mt(px(25.)).flex().gap(px(8.)).children(buttons));
        let times = div().flex_none().h(px(13.)).mt(px(9.)).flex().justify_between();
        let times = times.child(small("5 minutes ago", SECONDARY)).child(small("Now", SECONDARY));
        let graph = div().flex_1().min_w_0().h_full().flex().flex_col().child(self.course(target)).child(times);
        let panel = div().id("loudness").size_full().px(px(EDGE)).pt(px(2.)).pb(px(28.)).flex().gap(px(24.));
        (None, panel.child(graph).child(numbers).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_as_shown() {
        assert_eq!(compared(-21.34, -23.0), ("1.7 LU above the target".into(), true));
        // what counts is what people see
        assert_eq!(compared(-24.04, -23.0), ("1.0 LU below the target".into(), false));
        assert_eq!(compared(-23.02, -23.0), ("As loud as the target".into(), false));
        assert_eq!(number(Some(-0.04), "dBTP").as_deref(), Some("0.0 dBTP"));
        assert_eq!((number(None, "LU"), up(0.0), up(-50.0)), (None, 1.0, 0.0));
    }
}

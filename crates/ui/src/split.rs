//! The line between inputs and buses, which scroll apart, from the design (FigCraft, "Inputs and buses apart").

use crate::look::*;
use crate::mixer::{Held, Mixer};
use gpui::{
    AccessibleAction, Context, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, Role, div, prelude::*, px, rgb,
};

/// The room for the mouse
const LINE_WIDTH: f32 = 12.0;
/// What's around the strips of a side
const EDGES: f32 = 22.0;
/// Each side keeps room for one strip.
const LEAST: f32 = STRIP_WIDTH + EDGES;
/// How far a key moves it
const STEP: f32 = 16.0;

/// How wide the inputs' side is. Without a share that somebody chose, they have the room they need, up to half.
fn place(width: f32, inputs: usize, share: Option<f32>) -> f32 {
    let needed = EDGES + inputs as f32 * (STRIP_WIDTH + 8.0) + 64.0;
    let wanted = share.map_or(needed.min((width - LINE_WIDTH) / 2.0), |s| s * width);
    wanted.min(width - LINE_WIDTH - LEAST).max(LEAST).round()
}

impl Mixer {
    pub fn split_at(&self) -> f32 {
        place(self.width, self.layout.inputs.len(), self.login.choices.inputs_share)
    }
    /// Moves it, without writing that down yet.
    pub fn move_split(&mut self, to: f32) {
        // where it can be, so that it comes back at once from beyond that
        let to = place(self.width, 0, Some(to / self.width.max(1.0)));
        self.login.choices.inputs_share = Some(to / self.width.max(1.0));
    }
    pub fn keep_split(&mut self) {
        self.login.choose(self.login.choices);
    }
    fn nudge_split(&mut self, by: f32, cx: &mut Context<Self>) {
        self.move_split(self.split_at() + by);
        self.keep_split();
        cx.notify();
    }
    /// The mouse is up.
    pub fn let_go(&mut self) {
        match self.drag.take().map(|d| d.held()) {
            Some(Held::Split) => self.keep_split(),
            Some(Held::Strip(_)) => self.drop_strip(),
            _ => {}
        }
    }

    pub fn split_line(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let held = self.drag.as_ref().is_some_and(|d| d.held() == Held::Split);
        let (line, handle) = if held { (PHYSICAL.0, PHYSICAL.0) } else { (POPUP_BORDER, OFF) };
        let (more, less) = (cx.entity().downgrade(), cx.entity().downgrade());
        let share = self.split_at() / self.width.max(1.0);
        div()
            .id("split")
            .debug_selector(|| "split".into())
            .group("split")
            .role(Role::Splitter)
            .aria_label("Room for inputs and buses")
            .aria_numeric_value(f64::from(share * 100.0).round())
            .aria_min_numeric_value(0.0)
            .aria_max_numeric_value(100.0)
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = more.update(cx, |this, cx| this.nudge_split(STEP, cx));
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = less.update(cx, |this, cx| this.nudge_split(-STEP, cx));
            })
            .focusable()
            .tab_stop(true)
            .flex_none()
            .w(px(LINE_WIDTH))
            .h_full()
            .pb(px(4.))
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .cursor_col_resize()
            .focus_visible(|s| s.bg(rgb(BUTTON)))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| match e.keystroke.key.as_str() {
                "left" => this.nudge_split(-STEP, cx),
                "right" => this.nudge_split(STEP, cx),
                _ => {}
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    if e.click_count == 2 {
                        this.drag = None;
                        this.login.choices.inputs_share = None;
                        this.keep_split();
                    } else {
                        let at = this.split_at() / this.width.max(1.0);
                        this.hold(Held::Split, e.position, [at; 2], [this.width, f32::INFINITY]);
                    }
                    cx.notify();
                }),
            )
            .child(div().w(px(if held { 2. } else { 1. })).h_full().bg(rgb(line)))
            .child(
                div().absolute().top_0().left_0().size_full().flex().items_center().justify_center().child(
                    div()
                        .w(px(5.))
                        .h(px(36.))
                        .rounded(px(3.))
                        .bg(rgb(handle))
                        .when(!held, |d| d.group_hover("split", |s| s.bg(rgb(SECONDARY)))),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_have_room() {
        // just after the last input, and not beyond the middle
        assert_eq!(place(1256.0, 2, None), 414.0);
        assert_eq!(place(1256.0, 9, None), 622.0);
        // one strip always fits
        assert_eq!(place(1256.0, 0, None), LEAST);
        assert_eq!(place(1256.0, 3, Some(0.0)), LEAST);
        assert_eq!(place(800.0, 3, Some(1.0)), 800.0 - LINE_WIDTH - LEAST);
        // it keeps its share
        assert_eq!((place(1000.0, 1, Some(0.3)), place(2000.0, 1, Some(0.3))), (300.0, 600.0));
    }
}

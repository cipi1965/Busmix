//! A line of text to edit, for names. Works with input methods, which GPUI leaves to each program.

use crate::look::{OFF, TEXT, TRACK, VIRTUAL};
use gpui::{
    Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, EventEmitter, FocusHandle, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, Role, ShapedLine, TextAlign, TextRun, UTF16Selection,
    Window, actions, canvas, div, fill, point, prelude::*, px, rgb, rgba, size,
};
use std::ops::Range;

pub enum Ended {
    With(String),
    Cancelled,
}

pub struct Field {
    text: String,
    /// In bytes, like all positions here. The cursor is at the end.
    selected: Range<usize>,
    /// The cursor is at the start instead
    reversed: bool,
    /// What an input method is still working on
    marked: Option<Range<usize>>,
    focus: FocusHandle,
    line: Option<(ShapedLine, Bounds<Pixels>)>,
    ended: bool,
    /// Tab ended it, or Shift-Tab
    left: Option<bool>,
    /// Shown while it's empty. Only a search has it: that isn't over with Enter or a click elsewhere.
    hint: Option<&'static str>,
    /// For screen readers
    label: &'static str,
}

impl EventEmitter<Ended> for Field {}

actions!(busmix, [Cut, CopyText, Paste, SelectAll]);

/// Belongs to the character before it, e.g. an accent or a skin colour.
fn follows(c: char) -> bool {
    matches!(c as u32, 0x300..=0x36f | 0x200d | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0x1f3fb..=0x1f3ff)
}

impl Field {
    /// With all of the text selected.
    pub fn new(text: &str, label: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // a click anywhere else keeps the name, as usual on a Mac
        cx.on_blur(&focus, window, |this, _, cx| this.end(true, cx)).detach();
        Self::with(text, focus, None, label)
    }
    /// An empty one to search with. The keys that do nothing in it are left to what's around it.
    pub fn search(hint: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self::with("", focus, Some(hint), hint)
    }
    fn with(text: &str, focus: FocusHandle, hint: Option<&'static str>, label: &'static str) -> Self {
        Self {
            text: text.into(),
            selected: 0..text.len(),
            reversed: false,
            marked: None,
            focus,
            line: None,
            ended: false,
            left: None,
            hint,
            label,
        }
    }
    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }
    /// Whether Tab ended it, and if so, whether it was with Shift
    pub fn left_back(&self) -> Option<bool> {
        self.left
    }
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn end(&mut self, keep: bool, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.ended, true) {
            cx.emit(if keep { Ended::With(self.text.trim().into()) } else { Ended::Cancelled });
        }
    }

    fn cursor(&self) -> usize {
        if self.reversed { self.selected.start } else { self.selected.end }
    }
    fn before(&self, at: usize) -> usize {
        let whole = |(i, c): &(usize, char)| !follows(*c) && !self.text[..*i].ends_with('\u{200d}');
        self.text[..at].char_indices().rev().find(whole).map_or(0, |(i, _)| i)
    }
    fn after(&self, at: usize) -> usize {
        let whole = |(i, c): &(usize, char)| !follows(*c) && !self.text[..at + i].ends_with('\u{200d}');
        self.text[at..].char_indices().skip(1).find(whole).map_or(self.text.len(), |(i, _)| at + i)
    }

    fn go(&mut self, to: usize, select: bool, cx: &mut Context<Self>) {
        let other = if self.reversed { self.selected.end } else { self.selected.start };
        let other = if select { other } else { to };
        self.selected = to.min(other)..to.max(other);
        self.reversed = to < other;
        cx.notify();
    }

    fn replace(&mut self, range: Range<usize>, new: &str) -> Range<usize> {
        // pasted text can have several lines
        let new: String = new.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        self.text.replace_range(range.clone(), &new);
        let end = range.start + new.len();
        self.selected = end..end;
        self.reversed = false;
        range.start..end
    }
    fn insert(&mut self, new: &str, cx: &mut Context<Self>) {
        self.marked = None;
        self.replace(self.selected.clone(), new);
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected = 0..self.text.len();
        self.reversed = false;
        cx.notify();
    }
    fn copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        if !self.selected.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[self.selected.clone()].into()));
        }
        if cut {
            self.insert("", cx);
        }
    }
    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            self.insert(&text, cx);
        }
    }

    fn key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // an input method uses the same keys
        if self.marked.is_some() {
            return;
        }
        let m = &e.keystroke.modifiers;
        let (at, some) = (self.cursor(), !self.selected.is_empty());
        let far = if cfg!(target_os = "macos") { m.platform } else { false };
        match e.keystroke.key.as_str() {
            "enter" | "tab" | "escape" | "up" | "down" if self.hint.is_some() => return,
            "enter" => self.end(true, cx),
            "tab" => {
                self.left = Some(m.shift);
                self.end(true, cx)
            }
            "escape" => self.end(false, cx),
            "home" | "up" => self.go(0, m.shift, cx),
            "end" | "down" => self.go(self.text.len(), m.shift, cx),
            "left" if far => self.go(0, m.shift, cx),
            "right" if far => self.go(self.text.len(), m.shift, cx),
            "left" if some && !m.shift => self.go(self.selected.start, false, cx),
            "right" if some && !m.shift => self.go(self.selected.end, false, cx),
            "left" => self.go(self.before(at), m.shift, cx),
            "right" => self.go(self.after(at), m.shift, cx),
            "backspace" | "delete" => {
                if !some {
                    let back = e.keystroke.key == "backspace";
                    self.selected = if back { self.before(at)..at } else { at..self.after(at) };
                }
                self.insert("", cx);
            }
            "a" if m.secondary(cx) => self.select_all(cx),
            "c" | "x" if m.secondary(cx) => self.copy(e.keystroke.key == "x", cx),
            "v" if m.secondary(cx) => self.paste(cx),
            // the system turns it into text, or it's a shortcut of the window
            _ => return,
        }
        cx.stop_propagation();
    }

    fn at(&self, position: Point<Pixels>) -> usize {
        let Some((line, bounds)) = &self.line else { return 0 };
        line.closest_index_for_x(position.x - bounds.left()).min(self.text.len())
    }

    fn utf16_to_bytes(&self, range: &Range<usize>) -> Range<usize> {
        let one = |wanted: usize| {
            let mut count = 0;
            let found = self.text.char_indices().find(|(_, c)| {
                let here = count >= wanted;
                count += c.len_utf16();
                here
            });
            found.map_or(self.text.len(), |(i, _)| i)
        };
        let start = one(range.start);
        start..one(range.end).max(start)
    }
    fn bytes_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        let one = |to: usize| self.text[..to].encode_utf16().count();
        one(range.start)..one(range.end)
    }
}

impl EntityInputHandler for Field {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.utf16_to_bytes(&range);
        *adjusted = Some(self.bytes_to_utf16(&range));
        Some(self.text[range].into())
    }
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.bytes_to_utf16(&self.selected), reversed: self.reversed })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| self.bytes_to_utf16(m))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let marked = self.marked.take();
        let range = range.map(|r| self.utf16_to_bytes(&r)).or(marked).unwrap_or(self.selected.clone());
        self.replace(range, text);
        cx.notify();
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let marked = self.marked.take();
        let range = range.map(|r| self.utf16_to_bytes(&r)).or(marked).unwrap_or(self.selected.clone());
        let new = self.replace(range, text);
        if let Some(selected) = selected {
            // counted from the start of the new text
            let start = self.bytes_to_utf16(&new).start;
            let selected = self.utf16_to_bytes(&(start + selected.start..start + selected.end));
            self.selected = selected.start.min(new.end)..selected.end.min(new.end);
        }
        self.marked = (!new.is_empty()).then_some(new);
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.utf16_to_bytes(&range);
        let (line, _) = self.line.as_ref()?;
        let x = |i| bounds.left() + line.x_for_index(i);
        Some(Bounds::from_corners(point(x(range.start), bounds.top()), point(x(range.end), bounds.bottom())))
    }
    fn character_index_for_point(&mut self, at: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        let at = self.at(at);
        Some(self.bytes_to_utf16(&(at..at)).start)
    }
}

impl Render for Field {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = cx.entity();
        let search = self.hint.is_some();
        let hint = self.hint.filter(|_| self.text.is_empty());
        let text = canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                let this = field.read(cx);
                let (text, selected, cursor) = (this.text.clone(), this.selected.clone(), this.cursor());
                let (marked, focus) = (this.marked.clone(), this.focus.clone());
                let style = window.text_style();
                let run = TextRun { len: text.len(), font: style.font(), color: style.color, ..Default::default() };
                let size_of_text = style.font_size.to_pixels(window.rem_size());
                let line = window.text_system().shape_line(text.into(), size_of_text, &[run], None);
                // long names move, so that the cursor stays visible
                let moved = (line.x_for_index(cursor) - bounds.size.width + px(2.)).max(px(0.));
                let all = Bounds::new(point(bounds.left() - moved, bounds.top()), bounds.size);
                let focused = focus.is_focused(window);
                let mut mark = |range: Range<usize>, top: Pixels, colour| {
                    let (from, to) = (line.x_for_index(range.start), line.x_for_index(range.end));
                    let at = point(all.left() + from, all.top() + top);
                    let mark = Bounds::new(at, size((to - from).max(px(1.)), all.size.height - top));
                    window.paint_quad(fill(mark.intersect(&bounds), colour));
                };
                if !selected.is_empty() {
                    mark(selected, px(0.), rgba(VIRTUAL.0 << 8 | 0x66));
                } else if focused {
                    mark(cursor..cursor, px(0.), rgb(VIRTUAL.0));
                }
                if let Some(marked) = marked {
                    let mut mark = |range: Range<usize>| {
                        let (from, to) = (line.x_for_index(range.start), line.x_for_index(range.end));
                        let at = point(all.left() + from, all.bottom() - px(1.));
                        window.paint_quad(fill(Bounds::new(at, size(to - from, px(1.))), rgb(TEXT)));
                    };
                    mark(marked);
                }
                let height = bounds.size.height;
                let _ = line.paint(all.origin, height, TextAlign::Left, None, window, cx);
                window.handle_input(&focus, ElementInputHandler::new(all, field.clone()), cx);
                field.update(cx, |this, _| this.line = Some((line, all)));
            },
        );
        div()
            .id("name")
            .debug_selector(|| "name".into())
            .role(Role::TextInput)
            .aria_label(self.label)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            // from the Mac's menus
            .when(self.marked.is_none(), |d| {
                let d = d.on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)));
                d.on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all(cx)))
            })
            .when(self.marked.is_none() && !self.selected.is_empty(), |d| {
                let d = d.on_action(cx.listener(|this, _: &CopyText, _, cx| this.copy(false, cx)));
                d.on_action(cx.listener(|this, _: &Cut, _, cx| this.copy(true, cx)))
            })
            // what's typed isn't a step yet, and the mixer shouldn't change meanwhile
            .on_action(|_: &crate::Undo, _, _| {})
            .on_action(|_: &crate::Redo, _, _| {})
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    let at = this.at(e.position);
                    this.go(at, e.modifiers.shift, cx);
                    if e.click_count > 1 {
                        this.selected = 0..this.text.len();
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button == Some(MouseButton::Left) {
                    this.go(this.at(e.position), true, cx);
                }
            }))
            .occlude()
            .cursor_text()
            .relative()
            .w_full()
            .h(px(22.))
            .px(px(4.))
            .py(px(2.))
            .text_size(px(13.))
            .overflow_hidden()
            // a search is drawn by what's around it
            .when(!search, |d| {
                let d = d.font_weight(gpui::FontWeight::SEMIBOLD).rounded(px(5.));
                d.border_2().border_color(rgb(VIRTUAL.0)).bg(rgb(TRACK))
            })
            .children(hint.map(|h| div().absolute().left(px(4.)).top(px(3.)).text_color(rgb(OFF)).child(h)))
            .child(text.size_full())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    fn open<'a>(text: &str, cx: &'a mut TestAppContext) -> (gpui::Entity<Field>, &'a mut VisualTestContext) {
        let text = text.to_owned();
        cx.add_window_view(move |window, cx| Field::new(&text, "Name", window, cx))
    }

    #[gpui::test]
    fn typing_replaces_and_moves(cx: &mut TestAppContext) {
        let (field, cx) = open("Call mic", cx);
        let text = |cx: &mut VisualTestContext| field.read_with(cx, |f, _| f.text.clone());
        cx.run_until_parked();
        cx.simulate_input("Team");
        assert_eq!(text(cx), "Team");
        cx.simulate_keystrokes("left left backspace");
        cx.simulate_input("è🎮");
        assert_eq!(text(cx), "Tè🎮am");
        cx.simulate_keystrokes("backspace backspace shift-end delete");
        assert_eq!(text(cx), "T");
        cx.simulate_keystrokes("home delete delete left backspace");
        assert_eq!(text(cx), "");
    }

    #[gpui::test]
    fn joined_characters_stay_whole(cx: &mut TestAppContext) {
        let family = "👨\u{200d}👩\u{200d}👧";
        let (field, cx) = open(&format!("a{family}e\u{301}👍🏽b"), cx);
        cx.run_until_parked();
        cx.simulate_keystrokes("right");
        field.read_with(cx, |f, _| {
            let mut stops = vec![0];
            while *stops.last().unwrap() < f.text.len() {
                stops.push(f.after(*stops.last().unwrap()));
            }
            assert_eq!(stops.len(), 6, "{stops:?}");
            let back: Vec<_> = stops[1..].iter().map(|s| f.before(*s)).collect();
            assert_eq!(back, stops[..5]);
        });
    }

    #[gpui::test]
    fn input_methods_can_change_their_mind(cx: &mut TestAppContext) {
        let (field, cx) = open("🎮x", cx);
        cx.run_until_parked();
        field.update_in(cx, |f, window, cx| {
            f.go(f.text.len(), false, cx);
            f.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
            assert_eq!((f.text.as_str(), f.marked_text_range(window, cx)), ("🎮xni", Some(3..5)));
            f.replace_and_mark_text_in_range(None, "你", Some(1..1), window, cx);
            f.replace_text_in_range(None, "你好\n", window, cx);
            assert_eq!((f.text.as_str(), f.marked_text_range(window, cx)), ("🎮x你好 ", None));
            // from outside, anything may come
            f.replace_text_in_range(Some(1..900), "", window, cx);
            assert!(f.text.is_empty() || f.text == "🎮");
        });
    }
}

//! Putting strips in order by dragging them, from the design (FigCraft, "Order of strips").

use crate::look::*;
use crate::mixer::{Fader, Mixer};
use busmix_io::Strip;
use gpui::{AnyElement, Context, Pixels, deferred, div, point, prelude::*, px, rgb};
use std::time::Instant;

/// What's over a bus in its column: the title, and what's between
const OVER: f32 = 30.0;
/// This close to the edge, the row scrolls, by so much in a second
const EDGE: f32 = 40.0;
const SPEED: f32 = 700.0;

/// A strip that's being dragged
pub struct Moving {
    pub fader: Fader,
    /// Where the mouse is in the window, and where it took the strip, from its left
    x: f32,
    taken: f32,
    /// Its place among those of its kind when it's let go
    to: usize,
    drawn: Instant,
}

/// Those that a strip can be among
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Inputs,
    Physical,
    Virtual,
}

impl Mixer {
    fn kind(&self, fader: Fader) -> Option<Kind> {
        match fader {
            Fader::Input(i) => self.layout.input(i).map(|_| Kind::Inputs),
            Fader::Bus(b) => {
                let bus = self.layout.bus(b)?;
                Some(if bus.goes.is_physical() { Kind::Physical } else { Kind::Virtual })
            }
            _ => None,
        }
    }

    /// The strips of a kind with their names, as they're shown now
    pub fn in_order(&self, kind: Kind) -> Vec<(Fader, String)> {
        let mut all: Vec<_> = match kind {
            Kind::Inputs => self.layout.inputs.iter().map(|i| (Fader::Input(i.index), i.name.clone())).collect(),
            _ => {
                let buses = self.layout.buses.iter().filter(|b| b.goes.is_physical() == (kind == Kind::Physical));
                buses.map(|b| (Fader::Bus(b.index), b.name.clone())).collect()
            }
        };
        if let Some(moving) = &self.moving
            && let Some(from) = all.iter().position(|(f, _)| *f == moving.fader)
        {
            let strip = all.remove(from);
            all.insert(moving.to.min(all.len()), strip);
        }
        all
    }

    /// Which side a kind is on, and its first strip's place there
    fn first(&self, kind: Kind) -> (usize, usize) {
        match kind {
            Kind::Inputs => (0, 0),
            Kind::Physical => (1, 0),
            // after the others, and what adds one
            Kind::Virtual => (1, self.layout.buses.iter().filter(|b| b.goes.is_physical()).count() + 1),
        }
    }
    /// The left of a place in the window
    fn left_of(&self, kind: Kind, place: usize) -> Option<f32> {
        let (side, first) = self.first(kind);
        let side = &self.sides[side];
        Some(f32::from(side.bounds_for_item(first + place)?.left() + side.offset().x))
    }

    /// The mouse has gone far enough for it to be no click.
    pub fn move_strip(&mut self, fader: Fader, from: Pixels, to: Pixels) {
        if self.moving.is_none() {
            let Some(kind) = self.kind(fader) else { return };
            let place = self.in_order(kind).iter().position(|(f, _)| *f == fader);
            let Some((at, left)) = place.and_then(|p| Some((p, self.left_of(kind, p)?))) else { return };
            let taken = f32::from(from) - left;
            self.moving = Some(Moving { fader, x: 0.0, taken, to: at, drawn: Instant::now() });
        }
        if let Some(moving) = &mut self.moving {
            moving.x = to.into();
        }
        self.find_place();
    }
    /// The place that's nearest to where the strip is
    fn find_place(&mut self) {
        let Some(moving) = &self.moving else { return };
        let Some(kind) = self.kind(moving.fader) else { return };
        let left = moving.x - moving.taken;
        let away = |place: &usize| self.left_of(kind, *place).map_or(f32::MAX, |l| (l - left).abs());
        let nearest = (0..self.in_order(kind).len()).min_by(|a, b| away(a).total_cmp(&away(b)));
        if let (Some(nearest), Some(moving)) = (nearest, &mut self.moving) {
            moving.to = nearest;
        }
    }
    /// The mouse is up.
    pub fn drop_strip(&mut self) {
        if let Some(moving) = self.moving.take()
            && let Some(strip) = moving.fader.strip()
        {
            self.place_strip(strip, moving.to);
        }
    }
    pub fn place_strip(&mut self, strip: Strip, to: usize) {
        self.session.move_strip(strip, to);
        self.layout = self.session.layout();
    }

    /// Scrolls while a strip is held at an edge. Called for each frame.
    pub fn scroll_moving(&mut self) {
        let Some(kind) = self.moving.as_ref().and_then(|m| self.kind(m.fader)) else {
            self.moving = None;
            return;
        };
        let side = self.sides[self.first(kind).0].clone();
        let Some(moving) = &mut self.moving else { return };
        let time = moving.drawn.elapsed().as_secs_f32().min(0.1);
        moving.drawn = Instant::now();
        let bounds = side.bounds();
        let by = match px(moving.x) {
            x if x < bounds.left() + px(EDGE) => SPEED * time,
            x if x > bounds.right() - px(EDGE) => -SPEED * time,
            _ => return,
        };
        let now = side.offset();
        let x = (now.x + px(by)).clamp(-side.max_offset().x, px(0.));
        side.set_offset(point(x, now.y));
        self.find_place();
    }

    /// A strip in the row, or where it will be while it's dragged
    pub fn strip_or_place(&self, fader: Fader, name: &str, cx: &mut Context<Self>) -> AnyElement {
        if self.moving.as_ref().is_none_or(|m| m.fader != fader) {
            return self.strip(fader, name, cx);
        }
        let place = div().debug_selector(|| "strip-place".into()).flex_none().w(px(STRIP_WIDTH)).h_full();
        place
            .min_h(px(STRIP_HEIGHT))
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(PHYSICAL.0))
            .bg(rgb(0x1c1e22))
            .into_any_element()
    }

    /// The strip that's dragged, over everything else
    pub fn lifted(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let moving = self.moving.as_ref()?;
        let kind = self.kind(moving.fader)?;
        let name = self.in_order(kind).into_iter().find(|(f, _)| *f == moving.fader)?.1;
        let (side, first) = self.first(kind);
        let row = self.sides[side].bounds_for_item(first)?;
        let over = px(if kind == Kind::Inputs { 0. } else { OVER });
        let strip = div()
            .absolute()
            .left(px(moving.x - moving.taken))
            .top(row.top() + over + px(8.))
            .w(px(STRIP_WIDTH))
            .h(row.size.height - over)
            .rounded(px(8.))
            .shadow_lg()
            .child(self.strip(moving.fader, &name, cx))
            .child(div().absolute().top_0().left_0().size_full().rounded(px(8.)).border_1().border_color(rgb(OFF)));
        Some(deferred(strip).with_priority(1).into_any_element())
    }
}

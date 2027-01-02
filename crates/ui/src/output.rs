//! Keeping the system at one of the mixer's outputs, and its volume buttons, from the design (FigCraft, "System output
//! and volume buttons").

use crate::choices::{Act, Row, item};
use crate::look::*;
use crate::mixer::{List, Mixer};
use crate::remote::{part, small};
use busmix_io::{From, Input, Layout, Source, new_id};
use gpui::{Context, Div, Role, Window, div, prelude::*, px, rgb};

const TITLE: &str = "Keep Busmix as the output";
const INPUT: &str = "Sound goes to";
const VOLUME: &str = "Volume buttons control";
const MAIN: &str = "Main output";
/// As in "the sound of it"
const SYSTEMS: &str = if cfg!(windows) { "Windows'" } else { "the Mac's" };

/// The inputs that the system's sound can go to
pub fn inputs(layout: &Layout) -> Vec<Row> {
    let kept = layout.kept_output().map(|i| i.index);
    let mut rows = vec![Row::Back(INPUT.into(), Act::Settings), Row::Break];
    rows.extend(layout.inputs.iter().filter(|i| i.is_output()).map(|i| {
        let detail = if i.channels == 2 { String::new() } else { crate::choices::channels(i.channels as u32) };
        item(&i.name, detail, kept == Some(i.index), Act::Keep(Some(i.index)))
    }));
    rows.extend([Row::Line, item("New virtual input", "", false, Act::Keep(None))]);
    rows
}

/// The buses that the volume buttons can control. `main` is the main output now.
pub fn volumes(layout: &Layout, main: Option<usize>) -> Vec<Row> {
    let main = main.and_then(|b| layout.bus(b)).map_or("", |b| &b.name);
    let mut rows = vec![Row::Back(VOLUME.into(), Act::Settings), Row::Break];
    rows.push(item(MAIN, main, layout.volume_buttons.is_none(), Act::VolumeButtons(None)));
    for physical in [true, false] {
        let buses = layout.buses.iter().filter(|b| b.goes.is_physical() == physical);
        let chosen = layout.volume_buttons;
        let buses = buses.map(|b| item(&b.name, "", chosen == Some(b.index), Act::VolumeButtons(Some(b.index))));
        let buses: Vec<_> = buses.collect();
        rows.extend((!physical && !buses.is_empty()).then_some(Row::Line));
        rows.extend(buses);
    }
    rows
}

impl Mixer {
    /// Adds an input for the system's sound, which is heard at the main output.
    fn add_system_audio(&self) -> busmix_io::Result<usize> {
        let layout = self.session.layout();
        let main = self.status.master.or(layout.main).and_then(|b| layout.bus(b));
        let main = main.or_else(|| layout.buses.iter().find(|b| b.goes.is_physical()));
        let input = Input {
            sources: vec![Source::new(From::Output)],
            to: main.map(|b| b.id.clone()).into_iter().collect(),
            ..Input::new(new_id(), layout.free_name("System audio"))
        };
        self.session.add_input(&input)
    }

    /// Keeps the system at this input, or at a new one.
    pub fn keep_at(&mut self, input: Option<usize>) {
        let input = input.map_or_else(|| self.add_system_audio(), Ok);
        self.problem = input.and_then(|i| self.session.keep_output(Some(i))).err();
    }

    fn turn_output(&mut self) {
        let layout = self.session.layout();
        if layout.kept_output().is_some() {
            self.problem = self.session.keep_output(None).err();
        } else {
            self.keep_at(layout.inputs.iter().find(|i| i.is_output()).map(|i| i.index));
        }
    }

    pub fn output_part(&self, cx: &mut Context<Self>) -> Div {
        let kept = self.layout.kept_output();
        let head = self.headed("output-on", TITLE, kept.is_some(), Self::turn_output, cx);
        let all = part().gap(px(8.)).child(head);
        let Some(kept) = kept else {
            let about =
                format!("All of {SYSTEMS} sound comes through the mixer, and the volume buttons can control a bus.");
            return all.child(small(about, SECONDARY));
        };
        let bus = self.layout.volume_buttons.and_then(|b| self.layout.bus(b));
        let bus = bus.map_or(MAIN.to_owned(), |b| b.name.clone());
        let rows = div().flex().flex_col().gap(px(6.));
        let rows = rows
            .child(self.output_row("output-input", INPUT, kept.name.clone(), List::SystemOutput, cx))
            .child(self.output_row("output-volume", VOLUME, bus, List::VolumeButtons, cx));
        let note = if self.output_is_lost() {
            small("Another program keeps changing the output. Turn this off and on to try again.", PROBLEM)
        } else {
            let note =
                format!("Buses set to \"Default output\" play on what you connect or choose in {SYSTEMS} sound menu.");
            small(note, SECONDARY)
        };
        all.child(rows).child(note)
    }

    fn output_is_lost(&self) -> bool {
        #[cfg(any(test, feature = "pictures"))]
        if self.pretend_lost {
            return true;
        }
        self.session.output_is_lost()
    }

    fn output_row(&self, id: &str, what: &str, now: String, list: List, cx: &mut Context<Self>) -> Div {
        let open = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(list, window, cx);
        };
        let button = self.pressable(id.into(), Role::Button, format!("{what}: {now}"), open, cx);
        let button = crate::settings::opener(button, now).w(px(160.));
        let row = div().flex().items_center().justify_between();
        row.child(div().text_color(rgb(SECONDARY)).child(what.to_owned())).child(button)
    }
}

//! Buses that are recorded into files: what's on their strips, and the panel with their settings. From the design
//! (FigCraft, "Recorder").

use crate::channels::setting;
use crate::look::*;
use crate::mixer::{List, Mixer};
use crate::plugins::{line, small};
use busmix_io::{FileKind, Format, Recorded, Recorder, RecorderStatus, recorded, room};
use gpui::{
    AnyElement, Context, Div, FocusHandle, FontWeight, IntoElement, PathPromptOptions, Role, Window, div, prelude::*,
    px, rgb,
};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

const WIDTH: f32 = 430.0;
/// How many of the last recordings are shown
const MOST: usize = 5;

/// What the disk has for a recorder, which is looked at elsewhere, as that can take a while
#[derive(Default)]
struct Files {
    last: Vec<Recorded>,
    /// How many bytes are free
    room: Option<u64>,
}

/// What a recorder's files depend on. If that's different, they're looked at again.
#[derive(Clone, PartialEq)]
struct Seen {
    bus: usize,
    name: String,
    recorder: Recorder,
    /// Not the size while it grows
    status: (bool, Option<PathBuf>, u64),
    opened: u64,
}

type Found = (Seen, Files);

struct One {
    seen: Seen,
    status: RecorderStatus,
    files: Files,
}

pub struct Recorders {
    all: Vec<One>,
    /// Goes up with each panel that's opened
    opened: u64,
    found: (Sender<Found>, Receiver<Found>),
}

impl Default for Recorders {
    fn default() -> Self {
        Self { all: vec![], opened: 0, found: channel() }
    }
}

impl Recorders {
    /// Looks at the disk again.
    pub fn look(&mut self) {
        self.opened += 1;
    }
    /// The last files of a recorder, as far as known
    #[cfg(test)]
    pub fn last(&self, bus: usize) -> &[Recorded] {
        self.get(bus).map_or(&[], |o| &o.files.last)
    }
    fn get(&self, bus: usize) -> Option<&One> {
        self.all.iter().find(|o| o.seen.bus == bus)
    }
}

pub fn clock(time: Duration) -> String {
    let all = time.as_secs();
    format!("{}:{:02}:{:02}", all / 3600, all / 60 % 60, all % 60)
}
/// Such as 480 MB and 1.9 GB, as the system shows them
fn size(bytes: u64) -> String {
    match bytes as f64 {
        b if b >= 99.5e9 => format!("{:.0} GB", b / 1e9),
        b if b >= 999.5e6 => format!("{:.1} GB", b / 1e9),
        b if b >= 999.5e3 => format!("{:.0} MB", b / 1e6),
        b => format!("{:.0} kB", b / 1e3),
    }
}
/// How long this can go on, about
fn lasts(room: u64, format: Format, channels: usize, rate: u32) -> String {
    let hours = room as f64 / format.bytes_per_second(channels, rate) / 3600.0;
    // an estimate isn't worth more than two digits
    let step = 10f64.powf(hours.max(1.0).log10().floor() - 1.0).max(1.0);
    match ((hours / step).round() * step, (hours * 60.0).floor()) {
        (_, minutes) if hours < 1.0 => format!("{minutes} minutes"),
        (1.0, _) => "1 hour".into(),
        (hours, _) => format!("{hours} hours"),
    }
}
fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into()
}
/// A folder as the user knows it: without what's before their own
fn shown(folder: &Path) -> String {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let inside = home.and_then(|h| folder.strip_prefix(h).ok().map(Path::to_owned));
    inside.filter(|f| f.components().next().is_some()).unwrap_or(folder.into()).display().to_string()
}
fn format_name(format: Format) -> String {
    format!("{}, {}", format.kind.name(), format.quality_name())
}

impl Mixer {
    /// Reads what recorders do, and looks at their files if something has changed.
    pub fn update_recorders(&mut self) {
        let recorders = &mut self.recorders;
        let places = self.layout.buses.iter().filter_map(|b| Some((b, b.recorder.as_ref()?)));
        recorders.all = places
            .map(|(bus, recorder)| {
                let status = self.session.recorder(bus.index);
                let size = if status.recording { 0 } else { status.bytes };
                let seen = Seen {
                    bus: bus.index,
                    name: bus.name.clone(),
                    recorder: recorder.clone(),
                    status: (status.recording, status.file.clone(), size),
                    opened: recorders.opened,
                };
                let before = recorders.all.iter().position(|o| o.seen.bus == bus.index);
                let before = before.map(|at| recorders.all.swap_remove(at));
                if before.as_ref().is_none_or(|b| b.seen != seen) {
                    let (found, seen) = (recorders.found.0.clone(), seen.clone());
                    std::thread::spawn(move || {
                        let mut last = recorded(&seen.recorder, &seen.name, MOST + 1);
                        // that isn't one of the last yet
                        last.retain(|f| !seen.status.0 || Some(&f.path) != seen.status.1.as_ref());
                        last.truncate(MOST);
                        let room = room(&seen.recorder);
                        let _ = found.send((seen, Files { last, room }));
                    });
                }
                // another name or folder has other files, but until they're known, these are better than none
                One { seen, status, files: before.map(|b| b.files).unwrap_or_default() }
            })
            .collect();
        for (seen, files) in recorders.found.1.try_iter() {
            let one = recorders.all.iter_mut().find(|o| o.seen == seen);
            if let Some(one) = one {
                one.files = files;
            }
        }
        #[cfg(feature = "pictures")]
        self.pretend_recorders();
    }

    /// What its strip says under the name, and whether that's a problem. None if the bus isn't a recorder.
    pub fn recorder_kind(&self, bus: usize) -> Option<(&'static str, bool)> {
        let status = &self.recorders.get(bus)?.status;
        Some(match (status.recording, &status.problem) {
            (true, _) => ("Recording", true),
            (false, Some(_)) => ("Stopped", true),
            (false, None) => ("Recorder", false),
        })
    }

    fn record(&mut self, bus: usize, on: bool, cx: &mut Context<Self>) {
        // why it couldn't start is on the strip
        let _ = self.session.record(bus, on);
        cx.notify();
    }

    /// The button, the last file and the format, at the bottom of its strip
    pub fn recorder_rows(&self, bus: usize, name: &str, cx: &mut Context<Self>) -> Option<Div> {
        let One { status, files, seen } = self.recorders.get(bus)?;
        let on = status.recording;
        let label = if on { format!("{name}: stop recording") } else { format!("{name}: record") };
        let mark = div().flex_none().size(px(8.)).bg(rgb(if on { 0xffffff } else { MUTED.0 }));
        let button = self
            .pressable(format!("record-{bus}"), Role::Button, label, move |this, _, cx| this.record(bus, !on, cx), cx)
            .flex_none()
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(7.))
            .rounded(px(4.))
            .border_1()
            .border_color(gpui::transparent_black())
            .bg(rgb(if on { MUTED.0 } else { BUTTON }))
            .text_color(rgb(if on { MUTED.1 } else { TEXT }))
            .hover(|s| s.opacity(0.85))
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .child(if on { mark.rounded(px(1.)) } else { mark.rounded_full() })
            .child(if on { "Stop" } else { "Record" })
            .children(on.then(|| div().font_weight(FontWeight::SEMIBOLD).child(clock(status.length))));

        let row = |text: String, colour: u32| div().h(px(19.)).truncate().text_color(rgb(colour)).child(text);
        let missed = (status.missed > Duration::ZERO)
            .then(|| format!("Slow disk: {:.1} s are silent", status.missed.as_secs_f32().max(0.1)));
        let last = status.file.as_ref().or(files.last.first().map(|f| &f.path));
        let file = match (status.problem.clone().or(missed), last) {
            (Some(problem), None) => row(problem, PROBLEM).into_any_element(),
            (problem, Some(path)) => {
                let (text, colour) = problem.map_or_else(|| (file_name(path), TEXT), |p| (p, PROBLEM));
                let label = format!("{text}. Shows {} in its folder", file_name(path));
                self.shows(format!("recorded-{bus}"), label, path.clone(), cx)
                    .child(row(text, colour))
                    .into_any_element()
            }
            (None, None) => row("Nothing recorded yet".into(), SECONDARY).into_any_element(),
        };
        let format = format_name(seen.recorder.format());
        let open = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.open_menu(List::Recorder(bus), window, cx);
        };
        let format = self
            .pressable(format!("recorder-{bus}"), Role::Button, format!("{format}: recorder settings"), open, cx)
            .flex_none()
            .h(px(19.))
            .flex()
            .gap(px(7.))
            .rounded(px(3.))
            .text_color(rgb(SECONDARY))
            .hover(|s| s.text_color(rgb(TEXT)))
            .focus_visible(|s| s.text_color(rgb(TEXT)).bg(rgb(BUTTON)))
            .child(div().min_w_0().truncate().child(format))
            .children(on.then(|| div().flex_none().child(size(status.bytes))));
        let rows = div().flex_none().flex().flex_col().text_size(px(11.)).child(button);
        Some(rows.child(div().h(px(4.))).child(file).child(format))
    }

    /// Something that shows a file in its folder
    fn shows(&self, id: String, label: String, path: PathBuf, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        self.pressable(id, Role::Button, label, move |_, _, cx| cx.reveal_path(&path), cx)
            .rounded(px(3.))
            .hover(|s| s.bg(rgb(BUTTON)))
            .focus_visible(|s| s.bg(rgb(BUTTON)))
    }

    fn set_recorder(&mut self, bus: usize, cx: &mut Context<Self>, change: impl FnOnce(&mut Recorder)) {
        let Some(mut recorder) = self.session.layout().bus(bus).and_then(|b| b.recorder.clone()) else { return };
        change(&mut recorder);
        self.problem = self.session.set_recorder(bus, recorder).err();
        cx.notify();
    }
    fn choose_folder(&mut self, bus: usize, cx: &mut Context<Self>) {
        let what = PathPromptOptions { files: false, directories: true, multiple: false, prompt: None };
        let chosen = cx.prompt_for_paths(what);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(folders))) = chosen.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.touch_key();
                this.set_recorder(bus, cx, |r| r.folder = folders.into_iter().next());
            });
        })
        .detach();
    }

    /// One that can't be chosen now looks faint.
    fn chip(
        &self,
        name: &'static str,
        text: String,
        [on, can]: [bool; 2],
        press: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if can {
            return self.one_of(format!("recorder-{name}-{text}"), text, on, press, cx);
        }
        let chip = div().flex_none().h(px(24.)).px(px(10.)).flex().items_center().rounded(px(4.)).text_size(px(11.));
        let chip = chip.bg(rgb(if on { LIT.0 } else { HIGHLIGHT })).text_color(rgb(if on { LIT.1 } else { TEXT }));
        chip.opacity(0.4).child(text).into_any_element()
    }

    pub fn recorder_panel(
        &self,
        bus: usize,
        name: &str,
        focus: &FocusHandle,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let One { status, files, seen } = self.recorders.get(bus)?;
        let (now, channels) = (seen.recorder.format(), self.layout.bus(bus)?.channels);
        let free = !status.recording;
        let kinds = FileKind::ALL.map(|kind| {
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.set_recorder(bus, cx, |r| {
                    if r.format != kind {
                        r.set_format(Format::of(kind));
                    }
                });
            };
            self.chip("format", kind.name().into(), [kind == now.kind, free && kind.fits(channels)], press, cx)
        });
        let qualities = now.kind.qualities().iter().map(|quality| {
            let (format, on) = (Format { quality: *quality, ..now }, *quality == now.quality);
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.set_recorder(bus, cx, |r| r.set_format(format));
            };
            let text = if on || now.kind.is_exact() { format.quality_name() } else { quality.to_string() };
            self.chip("quality", text, [on, free], press, cx)
        });
        let qualities: Vec<_> = qualities.collect();
        let folder = seen.recorder.folder().map_or_else(|e| e, |f| shown(&f));
        let field = div()
            .w(px(236.))
            .h(px(24.))
            .px(px(8.))
            .rounded(px(4.))
            .bg(rgb(WINDOW))
            .text_size(px(11.))
            .line_height(px(24.))
            .truncate()
            .child(folder);
        let label = "Choose the folder".to_owned();
        let choose = if free {
            let press = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| this.choose_folder(bus, cx);
            let choose = self.pressable("recorder-folder".into(), Role::Button, label, press, cx);
            small(choose, "Choose...").h(px(24.)).px(px(9.)).into_any_element()
        } else {
            self.chip("folder", "Choose...".into(), [false; 2], |_, _, _| {}, cx)
        };
        let about = match files.room {
            _ if channels > 2 && now.kind == FileKind::Opus => {
                "For each pair of channels. MP3 is only for 1 or 2 channels".into()
            }
            _ if channels == 1 && !now.kind.is_exact() => "For two channels. Mono takes half of that".into(),
            Some(room) => {
                let time = lasts(room, now, channels, now.kind.rate(self.layout.sound.rate));
                format!("{} free, enough for about {time}", size(room))
            }
            None => String::new(),
        };
        let quiet = |text: String| div().px(px(15.)).text_size(px(11.)).text_color(rgb(SECONDARY)).child(text);
        let mut content = div()
            .w(px(WIDTH - 2.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .pb(px(14.))
            .child(setting("Format").children(kinds))
            .child(setting("Quality").children(qualities))
            .child(setting("Folder").child(field).child(choose))
            .child(quiet(about));
        if !files.last.is_empty() {
            let rows = files.last.iter().enumerate().map(|(n, file)| {
                let long = file.length.map_or(String::new(), |l| format!("{}, ", clock(l)));
                let name = file_name(&file.path);
                let show = self.shows(format!("recorder-show-{n}"), format!("Show {name}"), file.path.clone(), cx);
                div()
                    .h(px(28.))
                    .px(px(15.))
                    .flex()
                    .items_center()
                    .text_size(px(11.))
                    .child(div().w(px(230.)).flex_none().pr(px(8.)).truncate().child(name))
                    .child(div().flex_1().text_color(rgb(SECONDARY)).child(format!("{long}{}", size(file.bytes))))
                    .child(show.px(px(5.)).child("Show"))
            });
            let rows = div().flex().flex_col().children(rows);
            content = content.child(line()).child(quiet("Last recordings".into())).child(rows);
        }
        Some(self.channel_frame("recorder", name.to_owned(), focus, None, vec![content.into_any_element()], cx))
    }

    /// Recordings that seem to be there
    #[cfg(feature = "pictures")]
    fn pretend_recorders(&mut self) {
        let Some(pretend) = self.pretend_recorder else { return };
        let layout = &self.layout;
        for one in &mut self.recorders.all {
            let folder = PathBuf::from("Music/Busmix");
            let file = |name: &str, seconds, bytes| {
                let (path, length) = (folder.join(name), Some(Duration::from_secs(seconds)));
                Recorded { path, length, bytes }
            };
            let wide = layout.bus(one.seen.bus).is_some_and(|b| b.channels > 2);
            one.files.room = Some(212_000_000_000);
            one.files.last = match (wide, pretend) {
                (true, _) => vec![file("Film 2026-12-30 21.04.opus", 6000, 190_000_000)],
                (_, "first" | "stopped") => vec![],
                _ => vec![
                    file("Recorder 2027-01-01 02.16.flac", 2890, 480_000_000),
                    file("Recorder 2026-12-30 21.04.wav", 6723, 1_900_000_000),
                ],
            };
            one.status = match (wide, pretend) {
                (false, "recording") => RecorderStatus {
                    recording: true,
                    file: Some(folder.join("Recorder 2027-01-01 02.16.flac")),
                    length: Duration::from_secs(754),
                    bytes: 125_000_000,
                    ..Default::default()
                },
                (false, "stopped") => RecorderStatus { problem: Some("The disk is full".into()), ..Default::default() },
                _ => RecorderStatus::default(),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_times_are_short() {
        assert_eq!(
            [size(4_000), size(480_200_000), size(1_900_000_000), size(212e9 as u64)],
            ["4 kB", "480 MB", "1.9 GB", "212 GB"]
        );
        assert_eq!(clock(Duration::from_secs(36_754)), "10:12:34");
        let wav = Format::default();
        let hour = 3600 * 288_000;
        assert_eq!(lasts(212e9 as u64, wav, 2, 48_000), "200 hours");
        assert_eq!([lasts(hour, wav, 2, 48_000), lasts(hour / 2, wav, 2, 48_000)], ["1 hour", "30 minutes"]);
        assert_eq!(lasts(12 * hour, wav, 2, 48_000), "12 hours");
    }
}

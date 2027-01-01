//! Buses that are recorded into files. The sound goes from the engine straight to the file's writer: it's never
//! stretched to fit another clock, as for a device.

use crate::session::{BusPlace, FILES, lock};
use crate::{Result, platform};
use busmix_engine::{BUSES, Patch, Tap};
use busmix_recorder::{Channels, Format, Kind, Recording, length};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// What is written, and where.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Recorder {
    pub format: Kind,
    /// Bits, where 32 are floating point, or kbit/s for each pair of channels
    pub quality: u32,
    /// Without one, it's Busmix in the user's music
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
}

impl Default for Recorder {
    fn default() -> Self {
        let Format { kind: format, quality } = Format::default();
        Self { format, quality, folder: None }
    }
}

impl Recorder {
    pub fn format(&self) -> Format {
        Format { kind: self.format, quality: self.quality }
    }
    pub fn set_format(&mut self, format: Format) {
        (self.format, self.quality) = (format.kind, format.quality);
    }
    pub fn folder(&self) -> Result<PathBuf> {
        match &self.folder {
            Some(folder) => Ok(folder.clone()),
            None => platform::music().map(|m| m.join("Busmix")).ok_or("There is no folder for music".into()),
        }
    }
    /// Chooses another format if this one can't have so many channels.
    pub(crate) fn fit(&mut self, channels: usize) {
        if !self.format.fits(channels) {
            // the best of one is the best of the other
            self.set_format(Format { kind: Kind::Opus, quality: self.quality.min(256) });
        }
    }
}

/// How a recorder is doing
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecorderStatus {
    pub recording: bool,
    /// The one that's recorded, or the last one since the mixer runs
    pub file: Option<PathBuf>,
    pub length: Duration,
    pub bytes: u64,
    /// What's silent in it because the disk was too slow
    pub missed: Duration,
    /// Why it couldn't start, or go on
    pub problem: Option<String>,
}

#[derive(Default)]
struct Place {
    recording: Option<Recording>,
    stopped: bool,
    /// The engine has its other end
    patched: bool,
    /// Why there is none
    problem: Option<String>,
}

pub(crate) struct Recorders {
    places: Vec<Place>,
    /// The engine's
    pub rate: u32,
}

impl Recorders {
    pub fn new(rate: u32) -> Self {
        Self { places: (0..BUSES).map(|_| Place::default()).collect(), rate }
    }

    pub fn start(&mut self, bus: &BusPlace, patch: &Mutex<Patch>) -> Result<()> {
        let settings = bus.recorder.as_ref().ok_or("It isn't a recorder")?;
        if self.status(bus.index).recording {
            return Ok(());
        }
        let (recording, problem) = match self.begin(bus, settings, patch) {
            Ok(recording) => (Some(recording), None),
            Err(e) => (None, Some(e)),
        };
        let result = problem.clone().map_or(Ok(()), Err);
        // if the last one is still in the engine, this takes its place, or it's taken away later
        let patched = recording.is_some() || self.places[bus.index].patched;
        self.places[bus.index] = Place { recording, patched, problem, stopped: false };
        result
    }
    fn begin(&self, bus: &BusPlace, settings: &Recorder, patch: &Mutex<Patch>) -> Result<Recording> {
        let folder = settings.folder()?;
        if settings.folder.is_none() {
            fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        }
        // as the system has them in its virtual devices
        let channels = Channels { count: bus.channels, sides_first: cfg!(target_os = "macos") };
        let path = free_path(&folder, &bus.name, platform::local_time(), settings.format);
        let (recording, tap) = Recording::start(&path, settings.format(), channels, self.rate)?;
        let all: Vec<_> = (0..bus.channels).collect();
        let mut patch = lock(patch);
        let output = FILES + bus.index;
        let done = patch.drain(output, Box::new(tap));
        let done =
            done.and_then(|()| patch.bus(4 * BUSES + bus.index, Some((output, Tap::to_device(all.len(), &all)))));
        if done.is_err() {
            // nothing was ever in it
            drop(recording);
            let _ = fs::remove_file(&path);
            return Err("The mixer isn't running".into());
        }
        Ok(recording)
    }
    /// Ends a file soon.
    pub fn stop(&mut self, bus: usize) {
        let place = &mut self.places[bus];
        place.recording.iter().for_each(Recording::stop);
        place.stopped = true;
    }
    /// The same for a strip that won't be a recorder any more
    pub fn forget(&mut self, bus: usize, patch: &Mutex<Patch>) {
        self.stop(bus);
        self.tidy(patch);
        let place = &mut self.places[bus];
        // it's whole when this is gone
        place.recording = None;
        place.problem = None;
    }
    /// Ends all files, and waits until they're whole.
    pub fn end(&mut self) {
        (0..BUSES).for_each(|b| self.stop(b));
        let wait = |p: &mut Place| {
            while p.recording.as_ref().is_some_and(|r| !r.progress().done) {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        self.places.iter_mut().for_each(wait);
    }
    /// Takes the other ends of files that have ended from the engine. If it's too busy, that's done the next time.
    pub fn tidy(&mut self, patch: &Mutex<Patch>) {
        for (bus, place) in self.places.iter_mut().enumerate().filter(|(_, p)| p.patched) {
            if place.stopped || place.recording.as_ref().is_none_or(|r| r.progress().done) {
                let mut patch = lock(patch);
                let gone = patch.bus(4 * BUSES + bus, None).and_then(|()| patch.output(FILES + bus, None));
                place.patched = gone.is_err();
            }
        }
    }
    pub fn status(&self, bus: usize) -> RecorderStatus {
        let place = &self.places[bus];
        let Some(recording) = &place.recording else {
            return RecorderStatus { problem: place.problem.clone(), ..Default::default() };
        };
        let now = recording.progress();
        RecorderStatus {
            recording: !place.stopped && !now.done,
            file: Some(recording.path().into()),
            length: now.length,
            bytes: now.bytes,
            missed: now.missed,
            problem: now.problem,
        }
    }
}

/// What a strip's files begin with: its name, without what a file's name can't have
fn stem(name: &str) -> String {
    let fits = |c: char| if c.is_control() || r#"/\:*?"<>|"#.contains(c) { '-' } else { c };
    let name: String = name.trim().trim_start_matches('.').chars().map(fits).collect();
    if name.is_empty() { "Recorder".into() } else { name }
}

/// A name that no file has yet. `time` is the year, month, day, hour and minute.
fn free_path(folder: &Path, name: &str, [year, month, day, hour, minute]: [u32; 5], kind: Kind) -> PathBuf {
    let first = format!("{} {year:04}-{month:02}-{day:02} {hour:02}.{minute:02}", stem(name));
    let path = |n: u32| match n {
        1 => folder.join(format!("{first}.{}", kind.extension())),
        _ => folder.join(format!("{first} {n}.{}", kind.extension())),
    };
    (1..).map(path).find(|p| !p.exists()).unwrap_or_else(|| path(1))
}

/// A file that was recorded before
#[derive(Clone, Debug, PartialEq)]
pub struct Recorded {
    pub path: PathBuf,
    /// None if that isn't known
    pub length: Option<Duration>,
    pub bytes: u64,
}

/// The last files of a strip with this name, the newest first. It looks at the disk, which can take a while.
pub fn recorded(recorder: &Recorder, name: &str, most: usize) -> Vec<Recorded> {
    let stem = stem(name);
    let ours = |path: &PathBuf| {
        let kind = path.extension().and_then(|e| e.to_str());
        let rest = path.file_stem().and_then(|f| f.to_str()).and_then(|f| f.strip_prefix(&stem));
        kind.is_some_and(|k| Kind::ALL.iter().any(|a| a.extension() == k)) && rest.is_some_and(is_dated)
    };
    let Some(files) = recorder.folder().ok().and_then(|f| fs::read_dir(f).ok()) else { return vec![] };
    let files = files.flatten().map(|f| f.path()).filter(ours);
    let mut all: Vec<_> = files.filter_map(|p| Some((fs::metadata(&p).ok()?, p))).collect();
    all.sort_by_key(|(about, path)| std::cmp::Reverse((about.modified().ok(), path.clone())));
    all.truncate(most);
    all.into_iter().map(|(about, path)| Recorded { length: length(&path), bytes: about.len(), path }).collect()
}

/// Such as ` 2027-01-01 02.16` or ` 2027-01-01 02.16 2`
fn is_dated(text: &str) -> bool {
    let shape = " 0000-00-00 00.00";
    let fits = |(c, s): (char, char)| if s == '0' { c.is_ascii_digit() } else { c == s };
    let Some((first, rest)) = text.split_at_checked(shape.len()) else { return false };
    let number = rest.strip_prefix(' ').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    first.chars().zip(shape.chars()).all(fits) && (rest.is_empty() || number)
}

/// How many bytes are free where a recorder writes. The folder may not be there yet.
pub fn room(recorder: &Recorder) -> Option<u64> {
    let folder = recorder.folder().ok()?;
    platform::free_space(folder.ancestors().find(|f| f.is_dir())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_named_after_their_strip_and_found_again() {
        let folder = std::env::temp_dir().join(format!("busmix-names-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let time = [2027, 1, 2, 3, 4];
        let first = free_path(&folder, " Mic: a/b ", time, Kind::Flac);
        assert_eq!(first.file_name().unwrap(), "Mic- a-b 2027-01-02 03.04.flac");
        fs::write(&first, "").unwrap();
        let second = free_path(&folder, "Mic: a/b", time, Kind::Flac);
        assert_eq!(second.file_name().unwrap(), "Mic- a-b 2027-01-02 03.04 2.flac");
        fs::write(&second, "").unwrap();
        for other in ["Mic- a-b 2 2027-01-02 03.04.flac", "Mic- a-b.flac", "Mic- a-b 2027-01-02 03.04.txt", "x.wav"] {
            fs::write(folder.join(other), "").unwrap();
        }
        assert_eq!([stem("..."), stem("..hidden")], ["Recorder", "hidden"]);
        let recorder = Recorder { folder: Some(folder.clone()), ..Default::default() };
        let mut found: Vec<_> = recorded(&recorder, "Mic: a/b", 9).into_iter().map(|r| r.path).collect();
        found.sort_by_key(|p| p.as_os_str().len());
        assert_eq!(found, [first, second]);
        assert_eq!(recorded(&recorder, "Mic: a/b", 1).len(), 1);
        assert!(room(&recorder).unwrap() > 0);
        let missing = Recorder { folder: Some(folder.join("not").join("there")), ..Default::default() };
        assert!(room(&missing).is_some() && recorded(&missing, "x", 9).is_empty());
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_time_is_one() {
        let [year, month, day, hour, minute] = platform::local_time();
        assert!(year > 2025 && (1..=12).contains(&month) && (1..=31).contains(&day) && hour < 24 && minute < 60);
        assert!(platform::music().unwrap().is_absolute());
    }
}

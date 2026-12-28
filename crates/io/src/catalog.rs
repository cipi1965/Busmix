//! The plugins on this computer. Each file is tried in a program of its own, once, and again when it has changed.

use crate::{Result, files};
use busmix_plugin_link::{Kind, Plugin};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, UNIX_EPOCH};

const FILE: &str = "plugins.toml";
/// Some ask for a licence when they're started, and wait
const PATIENCE: Duration = Duration::from_secs(30);

/// The program that runs plugins, next to this one. `BUSMIX_PLUGINS` can name another.
pub(crate) fn helper() -> Result<Command> {
    let name = if cfg!(windows) { "busmix-plugins.exe" } else { "busmix-plugins" };
    let path = match std::env::var_os("BUSMIX_PLUGINS") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe().map_err(|e| e.to_string())?.with_file_name(name),
    };
    if !path.exists() {
        return Err(format!("{name} is missing: install Busmix again"));
    }
    #[allow(unused_mut)]
    let mut command = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    Ok(command)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    kind: Kind,
    /// Its file, or an Audio Unit's ID
    what: String,
    /// It was tried as it was then
    version: String,
    /// An Audio Unit that doesn't work
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    problem: Option<String>,
    #[serde(default, rename = "plugin")]
    plugins: Vec<Plugin>,
}

/// One that can't be used
#[derive(Clone, Debug, PartialEq)]
pub struct Unusable {
    pub kind: Kind,
    pub name: String,
    pub problem: String,
}

/// What's known now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// By name, the system's own last
    pub plugins: Vec<Plugin>,
    pub unusable: Vec<Unusable>,
    /// Still looking: how many were tried, of how many
    pub looking: Option<(usize, usize)>,
    /// All were looked for since this program started
    pub complete: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default, rename = "file")]
    entries: Vec<Entry>,
}

#[derive(Default)]
struct Inner {
    entries: Vec<Entry>,
    looking: Option<(usize, usize)>,
    complete: bool,
}

#[derive(Clone)]
pub struct Catalog(Arc<Mutex<Inner>>);

#[derive(Deserialize)]
struct Listed {
    #[serde(default, rename = "plugin")]
    plugins: Vec<Plugin>,
}

/// Why something that was tried can't be used.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Refused {
    /// It took the helper with it
    Crashed,
    NoAnswer,
    /// What it said itself, or why it couldn't be tried
    Because(String),
}

/// Runs the helper and reads what it says.
pub(crate) fn try_out(args: &[&str], patience: Duration) -> std::result::Result<String, Refused> {
    let mut command = helper().map_err(Refused::Because)?;
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| Refused::Because(format!("it can't be tried: {e}")))?;
    let read = |from: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut data = vec![];
            from.map(|mut f| f.read_to_end(&mut data));
            String::from_utf8_lossy(&data).into_owned()
        })
    };
    let output = read(child.stdout.take().map(|o| Box::new(o) as _));
    let errors = read(child.stderr.take().map(|o| Box::new(o) as _));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < patience => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let Some(status) = status else { return Err(Refused::NoAnswer) };
    if status.success() {
        return Ok(output.join().unwrap_or_default());
    }
    // what plugins themselves print comes before
    let errors = errors.join().unwrap_or_default();
    let said = errors.lines().rev().find_map(|l| l.strip_prefix("busmix-plugins: "));
    let said = said.filter(|_| status.code() == Some(1));
    Err(said.map_or(Refused::Crashed, |s| Refused::Because(s.into())))
}

fn ask(args: &[&str]) -> Result<Vec<Plugin>> {
    let problem = match try_out(args, PATIENCE) {
        Ok(text) => return toml::from_str::<Listed>(&text).map(|l| l.plugins).map_err(|e| e.to_string()),
        Err(Refused::Crashed) => "Stopped working when it was tried".into(),
        Err(Refused::NoAnswer) => "Didn't answer when it was tried".into(),
        Err(Refused::Because(problem)) => problem,
    };
    let mut rest = problem.chars();
    let first = rest.next().map(|c| c.to_uppercase().to_string());
    Err(first.unwrap_or_default() + rest.as_str())
}

/// Those come with the system.
fn is_apples(kind: Kind, id: &str) -> bool {
    kind == Kind::AudioUnit && id.ends_with(":appl")
}

fn folders() -> Vec<PathBuf> {
    let from = |name: &str, rest: &str| std::env::var_os(name).map(|v| Path::new(&v).join(rest));
    let usual = if cfg!(windows) {
        vec![from("CommonProgramFiles", "VST3"), from("LOCALAPPDATA", "Programs/Common/VST3")]
    } else {
        vec![Some("/Library/Audio/Plug-Ins/VST3".into()), from("HOME", "Library/Audio/Plug-Ins/VST3")]
    };
    let more = std::env::var_os("BUSMIX_VST3").map(PathBuf::from);
    usual.into_iter().chain([more]).flatten().collect()
}

/// VST3 files in a folder and those in it, with when they changed.
fn files_in(folder: &Path, depth: usize, found: &mut Vec<(String, String)>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for path in entries.flatten().map(|e| e.path()) {
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("vst3")) {
            let inside = [path.join("Contents/Info.plist"), path.join("Contents"), path.clone()];
            let changed = inside.iter().find_map(|p| p.metadata().ok()?.modified().ok());
            let seconds = changed.and_then(|c| c.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            found.push((path.to_string_lossy().into_owned(), seconds.to_string()));
        } else if depth > 0 && path.is_dir() {
            files_in(&path, depth - 1, found);
        }
    }
}

impl Catalog {
    /// With what was found the last time.
    pub fn load() -> Self {
        let text = files::folder().ok().and_then(|f| std::fs::read_to_string(f.join(FILE)).ok()).unwrap_or_default();
        let saved: Saved = toml::from_str(&text).unwrap_or_default();
        Self(Arc::new(Mutex::new(Inner { entries: saved.entries, ..Default::default() })))
    }
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn found(&self) -> Found {
        let inner = self.lock();
        let mut plugins: Vec<Plugin> = inner.entries.iter().flat_map(|e| e.plugins.clone()).collect();
        plugins.sort_by_cached_key(|p| (is_apples(p.kind, &p.id), p.name.to_lowercase(), p.kind));
        let file_name = |e: &Entry| Path::new(&e.what).file_stem().map(|n| n.to_string_lossy().into_owned());
        let unusable = inner.entries.iter().filter_map(|e| {
            let problem = e.problem.clone()?;
            Some(Unusable { kind: e.kind, name: e.name.clone().or_else(|| file_name(e)).unwrap_or_default(), problem })
        });
        let mut unusable: Vec<Unusable> = unusable.collect();
        unusable.sort_by_cached_key(|u| u.name.to_lowercase());
        Found { plugins, unusable, looking: inner.looking, complete: inner.complete }
    }

    /// Where a plugin is, if it's here.
    pub(crate) fn find(&self, kind: Kind, id: &str) -> Option<Plugin> {
        let test = kind == Kind::Test;
        let test = test.then(|| Plugin {
            kind,
            id: id.into(),
            name: id.into(),
            maker: String::new(),
            path: String::new(),
            version: String::new(),
        });
        let inner = self.lock();
        test.or_else(|| {
            let mut all = inner.entries.iter().flat_map(|e| &e.plugins);
            all.find(|p| p.kind == kind && p.id == id && (p.path.is_empty() || Path::new(&p.path).exists())).cloned()
        })
    }

    /// Looks for all plugins, unless that's being done. With `again`, those that didn't work get another chance.
    /// `changed` is called whenever more is known.
    pub(crate) fn look(&self, again: bool, changed: impl Fn() + Send + 'static) {
        {
            let mut inner = self.lock();
            if inner.looking.is_some() {
                return;
            }
            inner.looking = Some((0, 0));
        }
        let catalog = self.clone();
        std::thread::spawn(move || {
            catalog.look_now(again, &changed);
            let mut inner = catalog.lock();
            (inner.looking, inner.complete) = (None, true);
            let text = toml::to_string(&Saved { entries: inner.entries.clone() });
            drop(inner);
            // without the file, they're all tried again the next time
            if let (Ok(folder), Ok(text)) = (files::folder(), text) {
                let _ = files::write(&folder.join(FILE), &text);
            }
            changed();
        });
    }

    fn look_now(&self, again: bool, changed: &impl Fn()) {
        // no plugin is to blame for that
        if helper().is_err() {
            return;
        }
        let mut files = vec![];
        folders().iter().for_each(|f| files_in(f, 3, &mut files));
        let file =
            |(what, version)| Entry { kind: Kind::Vst3, what, version, name: None, problem: None, plugins: vec![] };
        let mut all: Vec<Entry> = files.into_iter().map(file).collect();
        if cfg!(target_os = "macos") {
            let units = ask(&["--units"]).unwrap_or_default();
            all.extend(units.into_iter().map(|unit| Entry {
                kind: Kind::AudioUnit,
                what: unit.id.clone(),
                version: unit.version.clone(),
                name: None,
                problem: None,
                plugins: vec![unit],
            }));
        }
        let before = std::mem::take(&mut self.lock().entries);
        let mut left = vec![];
        for entry in all {
            let known =
                before.iter().find(|e| (e.kind, &e.what, &e.version) == (entry.kind, &entry.what, &entry.version));
            let known = known.filter(|e| !again || e.problem.is_none());
            let apple = is_apples(entry.kind, &entry.what);
            match known {
                Some(known) => self.lock().entries.push(known.clone()),
                None if apple => self.lock().entries.push(entry),
                None => left.push(entry),
            }
        }
        let many = left.len();
        for (n, mut entry) in left.into_iter().enumerate() {
            self.lock().looking = Some((n, many));
            changed();
            let kind = if entry.kind == Kind::Vst3 { "vst3" } else { "audio-unit" };
            match ask(&["--check", kind, &entry.what]) {
                Ok(plugins) => entry.plugins = plugins,
                Err(problem) => {
                    entry.name = entry.plugins.pop().map(|unit| unit.name);
                    entry.problem = Some(problem);
                }
            }
            self.lock().entries.push(entry);
        }
    }
}

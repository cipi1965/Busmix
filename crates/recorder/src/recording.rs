use crate::{Channels, Format, Result, writer};
use busmix_engine::{Drain, Frame};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long the disk can stand still before something is missing, in seconds
const ROOM: usize = 4;
const WAIT: Duration = Duration::from_millis(50);
/// How much is missing at most if the computer stops
const KEEP: Duration = Duration::from_secs(5);

/// What the engine gives its sound to
pub struct Tap {
    ring: rtrb::Producer<Frame>,
    /// Where something is missing, in frames since it began, and how much
    gaps: rtrb::Producer<(u64, u64)>,
    gap: u64,
    written: u64,
    pairs: usize,
}

/// The other end
struct Coming {
    ring: rtrb::Consumer<Frame>,
    gaps: rtrb::Consumer<(u64, u64)>,
    read: u64,
    pairs: usize,
    /// Of a pair with one channel, only the first side counts
    channels: usize,
}

impl Drain for Tap {
    fn pairs(&self) -> usize {
        self.pairs
    }
    fn send(&mut self, frames: &[Frame], _: u32) {
        let count = frames.len() / self.pairs;
        if self.gap > 0 && self.ring.slots() >= frames.len() && self.gaps.push((self.written, self.gap)).is_ok() {
            self.gap = 0;
        }
        let chunk = if self.gap == 0 { self.ring.write_chunk_uninit(frames.len()).ok() } else { None };
        match chunk {
            Some(chunk) => {
                chunk.fill_from_iter(frames.iter().copied());
                self.written += count as u64;
            }
            None => self.gap += count as u64,
        }
    }
}

impl Coming {
    /// Adds what's there to `out`, with silence for what's missing. Returns how much that is, in frames.
    fn take(&mut self, out: &mut Vec<f32>) -> u64 {
        let mut missed = 0;
        loop {
            let there = (self.ring.slots() / self.pairs) as u64;
            let gap = self.gaps.peek().ok().copied();
            let until = gap.map_or(there, |(at, _)| there.min(at - self.read));
            if let Ok(chunk) = self.ring.read_chunk(until as usize * self.pairs) {
                let sides = self.channels.min(2);
                out.extend(chunk.into_iter().flat_map(|f| f.into_iter().take(sides)));
                self.read += until;
            }
            let Some((_, count)) = gap.filter(|(at, _)| *at == self.read) else { return missed };
            out.resize(out.len() + count as usize * self.channels, 0.0);
            missed += count;
            let _ = self.gaps.pop();
        }
    }
}

fn tap(channels: usize, rate: u32) -> (Tap, Coming) {
    let pairs = channels.div_ceil(2);
    let (ring, coming) = rtrb::RingBuffer::new(ROOM * rate as usize * pairs);
    let (gaps, gaps_coming) = rtrb::RingBuffer::new(64);
    let coming = Coming { ring: coming, gaps: gaps_coming, read: 0, pairs, channels };
    (Tap { ring, gaps, gap: 0, written: 0, pairs }, coming)
}

#[derive(Default)]
struct State {
    stop: AtomicBool,
    done: AtomicBool,
    frames: AtomicU64,
    missed: AtomicU64,
    bytes: AtomicU64,
    problem: Mutex<Option<String>>,
}

/// How a recording is doing
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub length: Duration,
    /// How large the file is
    pub bytes: u64,
    /// What's silent in it because the disk was too slow
    pub missed: Duration,
    /// Why it ended
    pub problem: Option<String>,
    /// The file is whole, and nothing more gets into it.
    pub done: bool,
}

/// A file that's being written. It ends well when this is dropped.
pub struct Recording {
    path: PathBuf,
    rate: u32,
    state: Arc<State>,
    thread: Option<JoinHandle<()>>,
}

impl Recording {
    /// Makes a new file, which mustn't be there yet. The engine gets the tap.
    pub fn start(path: &Path, format: Format, channels: Channels, rate: u32) -> Result<(Self, Tap)> {
        format.check(channels.count)?;
        let file = File::options().read(true).write(true).create_new(true).open(path).map_err(|e| said(&e))?;
        let size = file.try_clone().map_err(|e| said(&e))?;
        let state = Arc::new(State::default());
        let (tap, coming) = tap(channels.count, rate);
        let ours = state.clone();
        let mut writer = writer(file, format, channels, rate).map_err(|e| said(&e))?;
        let run = move || {
            let result = write(&mut *writer, &size, coming, &ours, channels.count);
            // what's there is a file even if it can't go on
            let ended = writer.finish().and_then(|()| size.sync_all());
            if let Err(e) = result.and(ended) {
                *ours.problem.lock().unwrap_or_else(|e| e.into_inner()) = Some(said(&e));
            }
            ours.bytes.store(size.metadata().map_or(0, |m| m.len()), Relaxed);
            ours.done.store(true, Release);
        };
        let thread = std::thread::Builder::new().name("recorder".into()).spawn(run).map_err(|e| said(&e))?;
        Ok((Self { path: path.into(), rate, state, thread: Some(thread) }, tap))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn progress(&self) -> Progress {
        let long = |frames: &AtomicU64| Duration::from_secs_f64(frames.load(Relaxed) as f64 / self.rate as f64);
        Progress {
            length: long(&self.state.frames),
            bytes: self.state.bytes.load(Relaxed),
            missed: long(&self.state.missed),
            done: self.state.done.load(Acquire),
            problem: self.state.problem.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        }
    }
    /// Ends the file soon.
    pub fn stop(&self) {
        self.state.stop.store(true, Release);
    }
    /// Ends the file, and waits until it's whole.
    pub fn finish(mut self) -> Progress {
        self.end();
        self.progress()
    }
    fn end(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.end();
    }
}

fn write(
    writer: &mut dyn crate::Writer,
    file: &File,
    mut coming: Coming,
    state: &State,
    channels: usize,
) -> io::Result<()> {
    let (mut samples, mut kept) = (vec![], Instant::now());
    loop {
        let stop = state.stop.load(Acquire);
        state.missed.fetch_add(coming.take(&mut samples), Relaxed);
        writer.write(&samples)?;
        state.frames.fetch_add((samples.len() / channels) as u64, Relaxed);
        samples.clear();
        if stop {
            return Ok(());
        }
        if kept.elapsed() >= KEEP {
            writer.keep()?;
            file.sync_data()?;
            kept = Instant::now();
        }
        state.bytes.store(file.metadata()?.len(), Relaxed);
        std::thread::sleep(WAIT);
    }
}

fn said(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => "The disk is full".into(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => "The folder can't be written to".into(),
        io::ErrorKind::NotFound => "The folder is gone".into(),
        _ => e.to_string(),
    }
}

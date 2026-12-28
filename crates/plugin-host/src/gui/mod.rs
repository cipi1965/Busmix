//! The main thread's queue, and the windows plugins draw in.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::Mutex;

#[cfg(target_os = "macos")]
#[path = "mac.rs"]
mod system;
#[cfg(windows)]
#[path = "windows.rs"]
mod system;

pub use system::{Window, prepare, run};

type Job = Box<dyn FnOnce() + Send>;
static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());

/// Runs something in the main thread, after everything that was there before.
pub fn post(job: impl FnOnce() + Send + 'static) {
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push_back(Box::new(job));
    system::wake();
}

/// One after the other: while a plugin shows a question of its own, the system goes on delivering events, but the
/// next job has to wait.
fn work() {
    thread_local!(static BUSY: Cell<bool> = const { Cell::new(false) });
    if BUSY.replace(true) {
        return;
    }
    loop {
        let job = JOBS.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        let Some(job) = job else { break };
        job();
    }
    BUSY.set(false);
}

/// The size of a window's content, in the system's units
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

/// What a window tells its plugin, in the main thread.
pub trait Content {
    /// The nearest size the plugin can have
    fn fit(&self, size: Size) -> Size {
        size
    }
    fn resized(&self, _: Size) {}
}

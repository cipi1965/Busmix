//! What all kinds of plugins have in common.

use busmix_engine::Frame;
use busmix_plugin_link::{Kind, Plugin, Result};
use std::cell::UnsafeCell;
use std::sync::Arc;

/// Of the largest block plugins are asked for
pub const MOST_FRAMES: usize = busmix_engine::MAX_BLOCK;

/// A plugin in use, in the main thread.
pub trait Instance {
    /// What works on the sound. The same one each time.
    fn processor(&self) -> Arc<Processor>;
    /// How much later the sound comes out, in frames
    fn delay(&self) -> u32;
    /// Its settings
    fn state(&mut self) -> Option<Vec<u8>>;
    /// Shows its window, or brings it to the front. False if it has none.
    fn open(&mut self, title: &str) -> bool;
    fn has_window(&self) -> bool;
    fn close(&mut self);
    fn set_title(&mut self, title: &str);
    /// Called often while its window is open
    fn refresh(&mut self) {}
    /// It wants to be set up again, while its processor doesn't run
    fn wants_restart(&self) -> bool {
        false
    }
    fn restart(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Works on the sound, in an audio thread.
pub trait Process: Send {
    fn run(&mut self, audio: &mut [Frame]);
}

/// Shared by the main thread, which keeps it, and one lane, which runs it.
pub struct Processor(UnsafeCell<Box<dyn Process>>);

// only one lane has it, and that uses it in one thread
unsafe impl Send for Processor {}
unsafe impl Sync for Processor {}

impl Processor {
    pub fn new(process: impl Process + 'static) -> Arc<Self> {
        Arc::new(Self(UnsafeCell::new(Box::new(process))))
    }
    /// Safety: never from two threads at once
    pub unsafe fn run(&self, audio: &mut [Frame]) {
        unsafe { (*self.0.get()).run(audio) }
    }
}

pub fn load(key: u64, plugin: &Plugin, rate: u32, state: Option<&[u8]>) -> Result<Box<dyn Instance>> {
    match plugin.kind {
        Kind::Test => crate::test::load(&plugin.id, rate, state),
        Kind::Vst3 => crate::vst3::load(key, plugin, rate, state),
        #[cfg(target_os = "macos")]
        Kind::AudioUnit => crate::unit::load(key, plugin, rate, state),
        #[cfg(not(target_os = "macos"))]
        Kind::AudioUnit => Err("Audio Units only work on the Mac".into()),
    }
}

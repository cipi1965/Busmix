use crate::Frame;

/// Something outside the engine that a strip's sound goes through, just before its fader.
pub trait Insert: Send {
    /// Replaces the audio, at most [`crate::MAX_BLOCK`] frames. Returns whether it doesn't continue what the last call
    /// gave. Runs on an audio thread.
    fn run(&mut self, audio: &mut [Frame]) -> bool;
    /// The strip was out of use for a while: forgets what was heard.
    fn reset(&mut self);
}

/// Hides where the sound jumps from one thing to another, by letting the difference fade away.
#[derive(Default)]
pub struct Seam {
    last: Frame,
    offset: Frame,
}

impl Seam {
    const SECONDS: f32 = 0.002;

    /// `jump` says that the audio doesn't continue what was given before.
    pub fn run(&mut self, jump: bool, rate: u32, audio: &mut [Frame]) {
        let (Some(first), Some(last)) = (audio.first().copied(), audio.last().copied()) else { return };
        if jump {
            self.offset = [self.last[0] - first[0], self.last[1] - first[1]];
        }
        if self.offset != [0.0; 2] {
            let keep = (-1.0 / (Self::SECONDS * rate as f32)).exp();
            for frame in audio.iter_mut() {
                *frame = [frame[0] + self.offset[0], frame[1] + self.offset[1]];
                self.offset = self.offset.map(|o| if o.abs() < 1e-6 { 0.0 } else { o * keep });
            }
            self.last = audio[audio.len() - 1];
        } else {
            self.last = last;
        }
    }
}

/// A strip's insert, if it has one, on the audio thread.
#[derive(Default)]
pub(crate) struct Inserted {
    insert: Option<Box<dyn Insert>>,
    seam: Seam,
    changed: bool,
}

impl Inserted {
    pub fn replace(&mut self, new: Option<Box<dyn Insert>>) -> Option<Box<dyn Insert>> {
        self.changed = true;
        std::mem::replace(&mut self.insert, new)
    }
    pub fn reset(&mut self) {
        if let Some(insert) = &mut self.insert {
            insert.reset();
        }
        self.seam = Seam::default();
    }
    pub fn run(&mut self, rate: u32, audio: &mut [Frame]) {
        let jump = self.insert.as_mut().is_some_and(|i| i.run(audio));
        self.seam.run(jump | std::mem::take(&mut self.changed), rate, audio);
        if self.insert.is_some() {
            // whatever it is, it must not poison every bus
            audio.iter_mut().for_each(|f| *f = f.map(|s| if s.is_finite() { s } else { 0.0 }));
        }
    }
}

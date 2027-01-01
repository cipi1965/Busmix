//! How long recordings are, without reading all of them.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

/// None if it isn't one that this could have written
pub fn length(path: &Path) -> Option<Duration> {
    let mut file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let mut start = vec![];
    file.by_ref().take(4096).read_to_end(&mut start).ok()?;
    let seconds = match start.get(..4)? {
        b"RIFF" | b"RF64" => wav(&start, size)?,
        b"fLaC" => {
            let word = u64::from_be_bytes(start.get(18..26)?.try_into().ok()?);
            (word & 0xf_ffff_ffff) as f64 / (word >> 44) as f64
        }
        b"OggS" => {
            let at = size.saturating_sub(1 << 17);
            file.seek(SeekFrom::Start(at)).ok()?;
            let mut end = vec![];
            file.read_to_end(&mut end).ok()?;
            let last = end.windows(5).rposition(|w| w == b"OggS\0")?;
            let frames = u64::from_le_bytes(end.get(last + 6..last + 14)?.try_into().ok()?);
            let head = start.windows(8).position(|w| w == b"OpusHead")?;
            let early = u16::from_le_bytes(start.get(head + 10..head + 12)?.try_into().ok()?);
            frames.saturating_sub(early as u64) as f64 / 48_000.0
        }
        _ => mp3(&start, size)?,
    };
    Duration::try_from_secs_f64(seconds).ok()
}

/// By the size of the file, as the header may be from a moment before it ended
fn wav(start: &[u8], size: u64) -> Option<f64> {
    let after = |name: &[u8]| start.windows(4).position(|w| w == name).map(|at| at + 8);
    let format = after(b"fmt ")?;
    let each = u32::from_le_bytes(start.get(format + 8..format + 12)?.try_into().ok()?);
    Some((size.checked_sub(after(b"data")? as u64)?) as f64 / each as f64)
}

/// All its frames are as loud as the first
fn mp3(start: &[u8], size: u64) -> Option<f64> {
    const RATES: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    let [0xff, second, third, _] = *start.first_chunk()? else { return None };
    // MPEG 1, layer 3
    let rate = *RATES.get((third >> 4) as usize).filter(|r| second & 0xfe == 0xfa && **r > 0)?;
    Some(size as f64 / (rate as f64 * 125.0))
}

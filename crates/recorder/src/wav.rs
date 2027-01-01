//! WAV, and RF64 once it's larger than WAV can be.

use crate::{Channels, Rounding, Writer};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};

pub struct Wav {
    file: File,
    bits: u32,
    order: Vec<usize>,
    rate: u32,
    rounding: Option<Rounding>,
    bytes: Vec<u8>,
    /// Of sound
    length: u64,
    /// The largest file whose size fits in the header
    most: u64,
}

impl Wav {
    pub fn new(file: File, bits: u32, channels: Channels, rate: u32) -> io::Result<Self> {
        let rounding = (bits < 32).then(|| Rounding::new(bits));
        let order = channels.in_film_order();
        let mut wav = Self { file, bits, order, rate, rounding, bytes: vec![], length: 0, most: u32::MAX as u64 };
        let header = wav.header();
        wav.file.write_all(&header)?;
        Ok(wav)
    }

    fn header(&self) -> Vec<u8> {
        let (channels, float) = (self.order.len() as u16, self.bits == 32);
        let frame = channels * (self.bits / 8) as u16;
        let tag: u16 = if float { 3 } else { 1 };
        let mut format = vec![];
        // the longer kind says which speakers the channels are for
        format.extend(if channels > 2 { 0xfffe } else { tag }.to_le_bytes());
        format.extend(channels.to_le_bytes());
        format.extend(self.rate.to_le_bytes());
        format.extend((self.rate * frame as u32).to_le_bytes());
        format.extend(frame.to_le_bytes());
        format.extend((self.bits as u16).to_le_bytes());
        if channels > 2 {
            let speakers: u32 = match channels {
                6 => 0x3f,
                8 => 0x63f,
                _ => 0,
            };
            format.extend(22u16.to_le_bytes());
            format.extend((self.bits as u16).to_le_bytes());
            format.extend(speakers.to_le_bytes());
            format.extend(tag.to_le_bytes());
            format.extend([0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]);
        }
        let all = 4 + 36 + 8 + format.len() as u64 + 8 + self.length;
        let large = all > self.most;
        let short = |size: u64| if large { u32::MAX } else { size as u32 }.to_le_bytes();
        let mut header = vec![];
        header.extend(if large { b"RF64" } else { b"RIFF" });
        header.extend(short(all));
        // room for the sizes of a large one, which others skip
        header.extend(if large { b"WAVEds64" } else { b"WAVEJUNK" });
        header.extend(28u32.to_le_bytes());
        for size in [all, self.length, self.length / frame as u64] {
            header.extend(if large { size } else { 0 }.to_le_bytes());
        }
        header.extend([0; 4]);
        header.extend(b"fmt ");
        header.extend((format.len() as u32).to_le_bytes());
        header.extend(format);
        header.extend(b"data");
        header.extend(short(self.length));
        header
    }
}

impl Writer for Wav {
    fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        self.bytes.clear();
        for frame in samples.chunks_exact(self.order.len()) {
            for channel in &self.order {
                match &mut self.rounding {
                    Some(rounding) => {
                        let bytes = rounding.round(frame[*channel]).to_le_bytes();
                        self.bytes.extend_from_slice(&bytes[..self.bits as usize / 8]);
                    }
                    None => self.bytes.extend_from_slice(&frame[*channel].to_le_bytes()),
                }
            }
        }
        self.file.write_all(&self.bytes)?;
        self.length += self.bytes.len() as u64;
        Ok(())
    }
    fn keep(&mut self) -> io::Result<()> {
        let header = self.header();
        let end = header.len() as u64 + self.length;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&header)?;
        // a write that failed may have left a part of a frame
        self.file.seek(SeekFrom::Start(end))?;
        Ok(())
    }
    fn finish(&mut self) -> io::Result<()> {
        self.keep()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_one_says_so_elsewhere() {
        let path = std::env::temp_dir().join(format!("busmix-large-{}.wav", std::process::id()));
        let file = File::create(&path).unwrap();
        let mut wav = Wav::new(file, 16, Channels { count: 2, sides_first: true }, 48_000).unwrap();
        wav.most = 4 + 36 + 24 + 8 + 400;
        wav.write(&[0.5; 200]).unwrap();
        wav.keep().unwrap();
        let small = std::fs::read(&path).unwrap();
        assert_eq!((&small[..4], &small[12..16]), (&b"RIFF"[..], &b"JUNK"[..]));
        assert_eq!(small[4..8], (small.len() as u32 - 8).to_le_bytes());
        wav.write(&[0.5; 2]).unwrap();
        wav.finish().unwrap();
        let large = std::fs::read(&path).unwrap();
        assert_eq!((&large[..8], &large[12..16]), (&b"RF64\xff\xff\xff\xff"[..], &b"ds64"[..]));
        let size = |at: usize| u64::from_le_bytes(large[at..at + 8].try_into().unwrap());
        assert_eq!([size(20), size(28), size(36)], [large.len() as u64 - 8, 404, 101]);
        assert_eq!(large.len(), small.len() + 4);
        let _ = std::fs::remove_file(&path);
    }
}

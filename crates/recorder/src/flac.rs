//! FLAC: the same samples in less room.

use crate::{Channels, Rounding, Writer, failed};
use flacenc::bitsink::MemSink;
use flacenc::component::{BitRepr, StreamInfo};
use flacenc::config::Encoder;
use flacenc::error::{Verified, Verify};
use flacenc::source::{Context, Fill, FrameBuf};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};

/// Frames in a block
const BLOCK: usize = 4096;

pub struct Flac {
    file: File,
    bits: u32,
    order: Vec<usize>,
    rate: u32,
    rounding: Rounding,
    encoder: Verified<Encoder>,
    info: StreamInfo,
    /// Samples for the next block
    waiting: Vec<i32>,
    blocks: usize,
    /// In blocks
    frames: u64,
    end: u64,
    /// Of all samples, as anything that reads the file can check
    sum: Context,
}

impl Flac {
    pub fn new(file: File, bits: u32, channels: Channels, rate: u32) -> io::Result<Self> {
        // The library knows rates up to 96 kHz, and only writes them into each block. This one has no short form, so
        // blocks say that the rate is in the file's header, where the right one is.
        let info = StreamInfo::new(65_537, channels.count, bits as usize).map_err(failed)?;
        let encoder = Encoder::default().into_verified().map_err(|(_, e)| failed(e))?;
        let (order, rounding) = (channels.in_film_order(), Rounding::new(bits));
        let (waiting, sum) = (Vec::with_capacity(BLOCK * channels.count), Context::new(bits as usize, channels.count));
        let mut flac =
            Self { file, bits, order, rate, rounding, encoder, info, waiting, blocks: 0, frames: 0, end: 0, sum };
        let header = flac.header([0; 16]);
        flac.file.write_all(&header)?;
        flac.end = header.len() as u64;
        Ok(flac)
    }

    /// Without a sum nothing is checked.
    fn header(&self, sum: [u8; 16]) -> Vec<u8> {
        let mut header = b"fLaC\x80\0\0\x22".to_vec();
        header.extend([(BLOCK as u16).to_be_bytes(); 2].concat());
        // how large blocks are isn't said
        header.extend([0; 6]);
        let (rate, channels, bits) = (self.rate as u64, self.order.len() as u64, self.bits as u64);
        let frames = if self.frames < 1 << 36 { self.frames } else { 0 };
        header.extend((rate << 44 | (channels - 1) << 41 | (bits - 1) << 36 | frames).to_be_bytes());
        header.extend(sum);
        header
    }

    fn block(&mut self) -> io::Result<()> {
        let count = self.waiting.len() / self.order.len();
        let mut block = FrameBuf::with_size(self.order.len(), count).map_err(failed)?;
        block.fill_interleaved(&self.waiting).map_err(failed)?;
        let coded = flacenc::encode_fixed_size_frame(&self.encoder, &block, self.blocks, &self.info).map_err(failed)?;
        let mut sink = MemSink::<u8>::new();
        coded.write(&mut sink).map_err(|_| failed("FLAC failed"))?;
        self.file.write_all(sink.as_slice())?;
        self.sum.fill_interleaved(&self.waiting).map_err(failed)?;
        self.end += sink.as_slice().len() as u64;
        self.frames += count as u64;
        self.blocks += 1;
        self.waiting.clear();
        Ok(())
    }
    fn set_header(&mut self, sum: [u8; 16]) -> io::Result<()> {
        let header = self.header(sum);
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&header)?;
        self.file.seek(SeekFrom::Start(self.end))?;
        Ok(())
    }
}

impl Writer for Flac {
    fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        for frame in samples.chunks_exact(self.order.len()) {
            self.waiting.extend(self.order.iter().map(|c| self.rounding.round(frame[*c])));
            if self.waiting.len() == BLOCK * self.order.len() {
                self.block()?;
            }
        }
        Ok(())
    }
    fn keep(&mut self) -> io::Result<()> {
        self.set_header([0; 16])
    }
    fn finish(&mut self) -> io::Result<()> {
        if !self.waiting.is_empty() {
            self.block()?;
        }
        let sum = self.sum.md5_digest();
        self.set_header(sum)
    }
}

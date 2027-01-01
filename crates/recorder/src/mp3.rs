//! MP3, with LAME.

use crate::{Kind, Resampling, Writer, failed};
use mp3lame_encoder::{
    Bitrate, Builder, Encoder, FlushGap, InterleavedPcm, MonoPcm, Quality, max_required_buffer_size,
};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};

/// LAME asks what the processor can do, and clang answers that with this. It's from a library that Rust doesn't link on
/// Intel Macs and for Windows. Zeros say that there's nothing special: this LAME has no code for it anyway, and what every
/// 64-bit Intel processor can do isn't asked.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
static __cpu_model: [u32; 4] = [0; 4];

pub struct Mp3 {
    file: File,
    encoder: Encoder,
    channels: usize,
    resampling: Option<Resampling>,
    bytes: Vec<u8>,
}

impl Mp3 {
    pub fn new(file: File, quality: u32, channels: usize, rate: u32) -> io::Result<Self> {
        // one channel needs half as much
        let bitrate = match quality * channels as u32 / 2 {
            64 => Bitrate::Kbps64,
            96 => Bitrate::Kbps96,
            128 => Bitrate::Kbps128,
            160 => Bitrate::Kbps160,
            192 => Bitrate::Kbps192,
            256 => Bitrate::Kbps256,
            _ => Bitrate::Kbps320,
        };
        let to = Kind::Mp3.rate(rate);
        let build = || {
            let builder = Builder::new()?.with_num_channels(channels as u8).ok()?.with_sample_rate(to).ok()?;
            let builder = builder.with_brate(bitrate).ok()?.with_quality(Quality::NearBest).ok()?;
            // how long it is, and what isn't the recording's at both ends
            builder.with_to_write_vbr_tag(true).ok()?.build().ok()
        };
        let encoder = build().ok_or_else(|| failed("MP3 failed"))?;
        Ok(Self { file, encoder, channels, resampling: Resampling::new(rate, to, channels), bytes: vec![] })
    }
    fn encode(&mut self, samples: &[f32]) -> io::Result<()> {
        self.bytes.clear();
        self.bytes.reserve(max_required_buffer_size(samples.len() / self.channels));
        match self.channels {
            1 => self.encoder.encode_to_vec(MonoPcm(samples), &mut self.bytes),
            _ => self.encoder.encode_to_vec(InterleavedPcm(samples), &mut self.bytes),
        }
        .map_err(failed)?;
        self.file.write_all(&self.bytes)
    }
}

impl Writer for Mp3 {
    fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        let Some(resampling) = &mut self.resampling else { return self.encode(samples) };
        let mut out = vec![];
        resampling.run(samples, &mut out);
        self.encode(&out)
    }
    fn keep(&mut self) -> io::Result<()> {
        // it can be played up to wherever it ends
        Ok(())
    }
    fn finish(&mut self) -> io::Result<()> {
        if let Some(mut resampling) = self.resampling.take() {
            let mut out = vec![];
            resampling.finish(&mut out);
            self.encode(&out)?;
        }
        self.bytes.clear();
        self.bytes.reserve(max_required_buffer_size(0));
        self.encoder.flush_to_vec::<FlushGap>(&mut self.bytes).map_err(failed)?;
        self.file.write_all(&self.bytes)?;
        let size = self.encoder.lame_tag_size();
        if size > 0 {
            // the first frame is empty until now
            let mut tag = Vec::with_capacity(size);
            if self.encoder.lame_tag_encode_to_vec(&mut tag).is_some() {
                self.file.seek(SeekFrom::Start(0))?;
                self.file.write_all(&tag)?;
                self.file.seek(SeekFrom::End(0))?;
            }
        }
        Ok(())
    }
}

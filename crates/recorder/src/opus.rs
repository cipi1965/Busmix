//! Opus in an Ogg file (RFC 7845).

use crate::{Channels, Resampling, Writer, failed};
use opus::{Application, Bitrate, MSEncoder};
use std::fs::File;
use std::io::{self, Write};

const RATE: u32 = 48_000;
/// Frames in a packet: 20 ms
const PACKET: usize = 960;
/// Packets on a page: a second
const PAGE: usize = 50;
/// Any number: there's only one stream in a file
const STREAM: u32 = 0x4275_736d;

pub struct Opus {
    file: File,
    encoder: MSEncoder,
    resampling: Option<Resampling>,
    order: Vec<usize>,
    /// At 48 kHz and in the file's order, for the next packet
    waiting: Vec<f32>,
    /// Frames that came so far, at 48 kHz
    frames: u64,
    /// What players leave out at the start
    early: u64,
    packet: Vec<u8>,
    page: Vec<u8>,
    /// How long the packets on the page are
    lengths: Vec<u8>,
    packets: usize,
    /// Frames up to the last packet
    coded: u64,
    pages: u32,
}

impl Opus {
    pub fn new(file: File, quality: u32, channels: Channels, rate: u32) -> io::Result<Self> {
        // from RFC 7845 and libopus: streams, those with two channels, and which of theirs each channel is
        let (streams, pairs, mapping): (u8, u8, &[u8]) = match channels.count {
            1 => (1, 0, &[0]),
            2 => (1, 1, &[0, 1]),
            4 => (2, 2, &[0, 1, 2, 3]),
            6 => (4, 2, &[0, 4, 1, 2, 3, 5]),
            _ => (5, 3, &[0, 6, 1, 2, 3, 4, 5, 7]),
        };
        let mut encoder = MSEncoder::new(RATE, streams, pairs, mapping, Application::Audio).map_err(failed)?;
        let whole = quality as i32 * 1000 * channels.count as i32 / 2;
        encoder.set_bitrate(Bitrate::Bits(whole)).map_err(failed)?;
        let early = encoder.get_lookahead().map_err(failed)? as u64;
        let mut opus = Self {
            file,
            encoder,
            resampling: Resampling::new(rate, RATE, channels.count),
            order: channels.in_vorbis_order(),
            waiting: vec![],
            frames: 0,
            early,
            packet: vec![0; 1275 * 3 * streams as usize],
            page: vec![],
            lengths: vec![],
            packets: 0,
            coded: 0,
            pages: 0,
        };
        let mut head = b"OpusHead\x01".to_vec();
        head.push(channels.count as u8);
        head.extend((early as u16).to_le_bytes());
        head.extend(rate.to_le_bytes());
        head.extend([0, 0]);
        if channels.count <= 2 {
            head.push(0);
        } else {
            head.extend([1, streams, pairs]);
            head.extend(mapping);
        }
        let mut tags = b"OpusTags".to_vec();
        for text in [::opus::version(), "ENCODER=Busmix"] {
            if text.starts_with("ENCODER") {
                tags.extend(1u32.to_le_bytes());
            }
            tags.extend((text.len() as u32).to_le_bytes());
            tags.extend(text.as_bytes());
        }
        for (packet, first) in [(head, 2), (tags, 0)] {
            opus.add(&packet);
            opus.turn(first, 0)?;
        }
        Ok(opus)
    }

    /// Puts a packet on the page.
    fn add(&mut self, packet: &[u8]) {
        self.lengths.extend(std::iter::repeat_n(255, packet.len() / 255));
        self.lengths.push((packet.len() % 255) as u8);
        self.page.extend(packet);
        self.packets += 1;
    }
    /// Writes the page. `kind` is 2 for the first and 4 for the last.
    fn turn(&mut self, kind: u8, end: u64) -> io::Result<()> {
        let mut page = b"OggS\0".to_vec();
        page.push(kind);
        page.extend(end.to_le_bytes());
        page.extend(STREAM.to_le_bytes());
        page.extend(self.pages.to_le_bytes());
        page.extend([0; 4]);
        page.push(self.lengths.len() as u8);
        page.append(&mut self.lengths);
        page.append(&mut self.page);
        let sum = sum(&page);
        page[22..26].copy_from_slice(&sum.to_le_bytes());
        (self.packets, self.pages) = (0, self.pages + 1);
        self.file.write_all(&page)
    }

    fn encode(&mut self) -> io::Result<()> {
        let whole = PACKET * self.order.len();
        let mut at = 0;
        while self.waiting.len() - at >= whole {
            let length = self.encoder.encode_float(&self.waiting[at..at + whole], &mut self.packet).map_err(failed)?;
            at += whole;
            // one always stays for the last page
            if self.packets == PAGE || self.lengths.len() + length / 255 + 1 > 255 {
                self.turn(0, self.coded)?;
            }
            let packet = std::mem::take(&mut self.packet);
            self.add(&packet[..length]);
            self.packet = packet;
            self.coded += PACKET as u64;
        }
        self.waiting.drain(..at);
        Ok(())
    }
    fn take(&mut self, samples: &[f32]) {
        for frame in samples.chunks_exact(self.order.len()) {
            self.waiting.extend(self.order.iter().map(|c| frame[*c]));
            self.frames += 1;
        }
    }
}

impl Writer for Opus {
    fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        match &mut self.resampling {
            None => self.take(samples),
            Some(resampling) => {
                let mut out = vec![];
                resampling.run(samples, &mut out);
                self.take(&out);
            }
        }
        self.encode()
    }
    fn keep(&mut self) -> io::Result<()> {
        // each page is whole
        Ok(())
    }
    fn finish(&mut self) -> io::Result<()> {
        if let Some(mut resampling) = self.resampling.take() {
            let mut out = vec![];
            resampling.finish(&mut out);
            self.take(&out);
        }
        // what's late comes out with silence after it
        let end = self.frames + self.early;
        let missing = end.next_multiple_of(PACKET as u64).max(PACKET as u64) - self.frames;
        self.waiting.extend(std::iter::repeat_n(0.0, missing as usize * self.order.len()));
        self.encode()?;
        self.turn(4, end)
    }
}

/// Ogg's
fn sum(page: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut all = [0; 256];
        let mut i = 0;
        while i < 256 {
            let (mut x, mut bit) = ((i as u32) << 24, 0);
            while bit < 8 {
                x = if x >> 31 == 1 { x << 1 ^ 0x04c1_1db7 } else { x << 1 };
                bit += 1;
            }
            all[i] = x;
            i += 1;
        }
        all
    };
    page.iter().fold(0, |sum, byte| sum << 8 ^ TABLE[(sum >> 24) as usize ^ *byte as usize])
}

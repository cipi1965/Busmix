//! What a packet looks like: 28 bytes that describe it, then the samples, channel after channel for each frame.

const HEADER: usize = 28;
/// So that a packet isn't split on its way
const MOST_DATA: usize = 1436;
/// Frames in a packet
const MOST_FRAMES: usize = 256;
const NAME: usize = 16;

/// The sample rates by their places in the protocol
const RATES: [u32; 21] = [
    6000, 12000, 24000, 48000, 96000, 192000, 384000, 8000, 16000, 32000, 64000, 128000, 256000, 512000, 11025, 22050,
    44100, 88200, 176400, 352800, 705600,
];

/// How samples are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample {
    U8,
    I16,
    I24,
    I32,
    F32,
    F64,
}

impl Sample {
    /// By their places in the protocol. The last two there, with 12 and 10 bits, are hardly used.
    const ALL: [Sample; 6] = [Sample::U8, Sample::I16, Sample::I24, Sample::I32, Sample::F32, Sample::F64];

    pub fn bits(self) -> u32 {
        8 * self.bytes() as u32
    }
    fn bytes(self) -> usize {
        match self {
            Sample::U8 => 1,
            Sample::I16 => 2,
            Sample::I24 => 3,
            Sample::I32 | Sample::F32 => 4,
            Sample::F64 => 8,
        }
    }
    fn read(self, b: &[u8]) -> f32 {
        let sample = match self {
            Sample::U8 => (b[0] as f32 - 128.0) / 128.0,
            Sample::I16 => i16::from_le_bytes([b[0], b[1]]) as f32 / 32_768.0,
            Sample::I24 => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            Sample::I32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
            Sample::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Sample::F64 => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        };
        // one that's no number would stay in every filter it gets to
        if sample.is_finite() { sample } else { 0.0 }
    }
    fn write(self, sample: f32, to: &mut Vec<u8>) {
        let whole = |most: f64| (sample as f64 * most).round().clamp(-most, most - 1.0);
        match self {
            Sample::U8 => to.push((whole(128.0) + 128.0) as u8),
            Sample::I16 => to.extend((whole(32_768.0) as i16).to_le_bytes()),
            Sample::I24 => to.extend(&(whole(8_388_608.0) as i32).to_le_bytes()[..3]),
            Sample::I32 => to.extend((whole(2_147_483_648.0) as i32).to_le_bytes()),
            Sample::F32 => to.extend(sample.to_le_bytes()),
            Sample::F64 => to.extend((sample as f64).to_le_bytes()),
        }
    }
}

/// What a stream sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub rate: u32,
    pub channels: usize,
    pub sample: Sample,
}

impl Format {
    /// How many frames fit in a packet
    pub fn most(&self) -> usize {
        (MOST_DATA / (self.channels * self.sample.bytes())).clamp(1, MOST_FRAMES)
    }
}

/// A packet with sound
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Packet<'a> {
    name: &'a [u8],
    pub format: Format,
    pub frames: usize,
    /// Goes up by one with each packet
    pub number: u32,
    data: &'a [u8],
}

impl<'a> Packet<'a> {
    /// None for what isn't sound that can be understood: VBAN also carries text, MIDI and compressed sound.
    pub fn read(bytes: &'a [u8]) -> Option<Self> {
        let (header, data) = bytes.split_at_checked(HEADER)?;
        let name = header[8..24].split(|b| *b == 0).next()?;
        // the kind of packet is above the rate, and the codec above the kind of sample
        if !header.starts_with(b"VBAN") || header[4] >> 5 != 0 || header[7] >> 3 != 0 || name.is_empty() {
            return None;
        }
        let rate = *RATES.get((header[4] & 0x1f) as usize)?;
        let sample = *Sample::ALL.get((header[7] & 7) as usize)?;
        let (frames, channels) = (header[5] as usize + 1, header[6] as usize + 1);
        let data = data.get(..frames * channels * sample.bytes())?;
        let number = u32::from_le_bytes([header[24], header[25], header[26], header[27]]);
        Some(Self { name, format: Format { rate, channels, sample }, frames, number, data })
    }

    pub fn name(&self) -> String {
        // some write more than the ASCII letters that are allowed
        self.name.iter().map(|b| if b.is_ascii_control() { ' ' } else { *b as char }).collect()
    }

    /// Of all channels, frame after frame
    pub fn samples(&self) -> impl Iterator<Item = f32> + '_ {
        let sample = self.format.sample;
        self.data.chunks_exact(sample.bytes()).map(move |b| sample.read(b))
    }

    /// Makes `to` a packet with these samples: at most [`Format::most`] frames.
    pub fn write(to: &mut Vec<u8>, name: &str, format: Format, number: u32, samples: impl Iterator<Item = f32>) {
        let rate = RATES.iter().position(|r| *r == format.rate).unwrap_or_default();
        let kind = Sample::ALL.iter().position(|s| *s == format.sample).unwrap_or_default();
        to.clear();
        to.extend(b"VBAN");
        to.extend([rate as u8, 0, (format.channels - 1) as u8, kind as u8]);
        to.extend(name.bytes().chain(std::iter::repeat(0)).take(NAME));
        to.extend(number.to_le_bytes());
        samples.for_each(|s| format.sample.write(s, to));
        let frames = (to.len() - HEADER) / (format.channels * format.sample.bytes());
        to[5] = frames.saturating_sub(1) as u8;
    }
}

/// Whether sound can be sent at this rate
pub fn has_rate(rate: u32) -> bool {
    RATES.contains(&rate)
}

/// Whether a stream can be called this
pub fn check_name(name: &str) -> Result<(), String> {
    let fits = !name.trim().is_empty() && name.len() <= NAME && name.bytes().all(|b| (0x20..0x7f).contains(&b));
    if fits { Ok(()) } else { Err(format!("Use 1 to {NAME} letters without accents, digits or signs")) }
}

/// The most similar name a stream can have
pub fn stream_name(name: &str) -> String {
    let plain = name.trim().chars().map(|c| if (' '..='~').contains(&c) { c } else { '_' });
    let name: String = plain.take(NAME).collect();
    if name.trim().is_empty() { "Busmix".into() } else { name.trim().into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEREO: Format = Format { rate: 48_000, channels: 2, sample: Sample::I16 };

    #[test]
    fn a_packet_looks_as_the_specification_says() {
        let mut bytes = vec![];
        Packet::write(&mut bytes, "Stream1", STEREO, 0x0102_0304, [0.5, -1.0, 0.0, 1.0].into_iter());
        assert_eq!(&bytes[..8], b"VBAN\x03\x01\x01\x01");
        assert_eq!(&bytes[8..24], b"Stream1\0\0\0\0\0\0\0\0\0");
        assert_eq!(bytes[24..], [4, 3, 2, 1, 0x00, 0x40, 0x00, 0x80, 0, 0, 0xff, 0x7f]);
        let packet = Packet::read(&bytes).unwrap();
        assert_eq!((packet.name().as_str(), packet.format, packet.frames), ("Stream1", STEREO, 2));
        assert_eq!(packet.number, 0x0102_0304);
        assert_eq!(packet.samples().collect::<Vec<_>>(), [0.5, -1.0, 0.0, 32_767.0 / 32_768.0]);
    }

    #[test]
    fn every_kind_of_sample_comes_back() {
        for sample in Sample::ALL {
            let (mut bytes, format) = (vec![], Format { sample, channels: 1, rate: 44_100 });
            let sent = [0.0, 0.25, -0.5, 0.75, -1.0];
            Packet::write(&mut bytes, "a", format, 0, sent.into_iter());
            assert_eq!(Packet::read(&bytes).unwrap().samples().collect::<Vec<_>>(), sent, "{sample:?}");
            Packet::write(&mut bytes, "a", format, 0, [2.0, -2.0].into_iter());
            let loud: Vec<_> = Packet::read(&bytes).unwrap().samples().collect();
            assert!(loud[0] > 0.99 && loud[1] <= -1.0, "{sample:?}: {loud:?}");
        }
        let (mut bytes, format) = (vec![], Format { sample: Sample::F32, ..STEREO });
        Packet::write(&mut bytes, "a", format, 0, [f32::NAN, f32::INFINITY].into_iter());
        assert_eq!(Packet::read(&bytes).unwrap().samples().collect::<Vec<_>>(), [0.0, 0.0]);
    }

    #[test]
    fn what_is_not_sound_is_left_alone() {
        let mut good = vec![];
        Packet::write(&mut good, "a", STEREO, 0, [0.0; 8].into_iter());
        let changed = |at: usize, to: u8| {
            let mut bytes = good.clone();
            bytes[at] = to;
            bytes
        };
        assert!(Packet::read(&good).is_some());
        // another protocol, text, a rate that isn't there, a codec, 12 bits, no name, and more frames than there are
        for (at, to) in [(0, b'X'), (4, 0x43), (4, 21), (7, 0x11), (7, 6), (8, 0), (5, 4)] {
            assert_eq!(Packet::read(&changed(at, to)), None, "{at}: {to}");
        }
        for length in 0..good.len() {
            assert_eq!(Packet::read(&good[..length]), None);
        }
    }

    #[test]
    fn packets_are_not_too_large() {
        let most = |channels, sample| Format { rate: 48_000, channels, sample }.most();
        assert_eq!((most(2, Sample::I16), most(2, Sample::I24), most(8, Sample::I24)), (256, 239, 59));
        assert_eq!(most(256, Sample::F64), 1);
    }

    #[test]
    fn names_are_short_and_plain() {
        assert!(check_name("Stream1").is_ok() && check_name("1234567890123456").is_ok());
        assert!(["", " ", "Küche", "12345678901234567", "a\n"].iter().all(|n| check_name(n).is_err()));
        assert_eq!(stream_name("Küche und Wohnzimmer"), "K_che und Wohnzi");
        assert_eq!((stream_name("  "), stream_name(" Speakers ")), ("Busmix".into(), "Speakers".into()));
        assert!(["", "ñ", "Küche und Wohnzimmer"].iter().all(|n| check_name(&stream_name(n)).is_ok()));
    }
}

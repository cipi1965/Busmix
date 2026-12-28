use std::ffi::c_void;

/// How a driver writes samples: how many bytes, how many bits of them, and in which order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample {
    /// A whole number of so many bytes, with so many bits at the lower end
    Whole {
        bytes: usize,
        bits: u32,
        big: bool,
    },
    Float {
        bytes: usize,
        big: bool,
    },
}

impl Sample {
    /// What a channel says it has. None for what isn't PCM.
    pub fn of(kind: i32) -> Option<Self> {
        let big = kind < 16;
        Some(match kind % 16 {
            _ if !(0..32).contains(&kind) => return None,
            0 => Self::Whole { bytes: 2, bits: 16, big },
            1 => Self::Whole { bytes: 3, bits: 24, big },
            2 => Self::Whole { bytes: 4, bits: 32, big },
            3 => Self::Float { bytes: 4, big },
            4 => Self::Float { bytes: 8, big },
            8 => Self::Whole { bytes: 4, bits: 16, big },
            9 => Self::Whole { bytes: 4, bits: 18, big },
            10 => Self::Whole { bytes: 4, bits: 20, big },
            11 => Self::Whole { bytes: 4, bits: 24, big },
            _ => return None,
        })
    }
    pub fn bytes(self) -> usize {
        let (Self::Whole { bytes, .. } | Self::Float { bytes, .. }) = self;
        bytes
    }

    /// Reads samples into `to`, one function for each.
    ///
    /// # Safety
    /// They're all there.
    pub unsafe fn read(self, from: *const c_void, to: impl Iterator<Item = impl FnOnce(f32)>) {
        let from = from.cast::<u8>();
        let get = |i: usize| -> [u8; 8] {
            let mut raw = [0; 8];
            unsafe { std::ptr::copy_nonoverlapping(from.add(i * self.bytes()), raw.as_mut_ptr(), self.bytes()) };
            raw
        };
        match self {
            // what nearly all have
            Self::Whole { bytes: 4, bits: 32, big: false } => to.enumerate().for_each(|(i, to)| {
                let whole = unsafe { from.cast::<i32>().add(i).read_unaligned() };
                to(whole as f32 / 2_147_483_648.0);
            }),
            Self::Whole { bytes, bits, big } => to.enumerate().for_each(|(i, to)| {
                let mut raw = get(i);
                if big {
                    raw[..bytes].reverse();
                }
                // to the upper end, for the sign
                let whole = (u64::from_le_bytes(raw) << (64 - bits)) as i64 >> (64 - bits);
                to((whole as f64 / (1u64 << (bits - 1)) as f64) as f32);
            }),
            Self::Float { bytes, big } => to.enumerate().for_each(|(i, to)| {
                let mut raw = get(i);
                if big {
                    raw[..bytes].reverse();
                }
                to(match bytes {
                    8 => f64::from_le_bytes(raw) as f32,
                    _ => f32::from_bits(u64::from_le_bytes(raw) as u32),
                });
            }),
        }
    }

    /// Writes samples. What's louder than full scale is cut off.
    ///
    /// # Safety
    /// There's room for all.
    pub unsafe fn write(self, to: *mut c_void, from: impl Iterator<Item = f32>) {
        let to = to.cast::<u8>();
        for (i, sample) in from.enumerate() {
            let (mut raw, bytes, big) = match self {
                Self::Whole { bytes, bits, big } => {
                    let full = (1u64 << (bits - 1)) as f64;
                    let whole = (sample as f64 * full).round().clamp(-full, full - 1.0) as i64;
                    (whole.to_le_bytes(), bytes, big)
                }
                Self::Float { bytes: 8, big } => ((sample as f64).to_le_bytes(), 8, big),
                Self::Float { bytes, big } => ((sample.to_bits() as u64).to_le_bytes(), bytes, big),
            };
            if big {
                raw[..bytes].reverse();
            }
            unsafe { std::ptr::copy_nonoverlapping(raw.as_ptr(), to.add(i * bytes), bytes) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(kind: i32, samples: &[f32]) -> Vec<u8> {
        let sample = Sample::of(kind).unwrap();
        let mut to = vec![0xee; samples.len() * sample.bytes()];
        unsafe { sample.write(to.as_mut_ptr().cast(), samples.iter().copied()) };
        to
    }

    #[test]
    fn every_kind_of_sample_comes_back() {
        let samples = [0.0, 0.5, -0.5, -1.0, 0.25, -0.123_456, 0.99];
        for kind in [0, 1, 2, 3, 4, 8, 9, 10, 11, 16, 17, 18, 19, 20, 24, 25, 26, 27] {
            let there = write(kind, &samples);
            let mut back = [9.0; 7];
            let sample = Sample::of(kind).unwrap();
            unsafe { sample.read(there.as_ptr().cast(), back.iter_mut().map(|to| |s| *to = s)) };
            let exact = if matches!(sample, Sample::Whole { bits: 16, .. }) { 2e-5 } else { 5e-6 };
            for (a, b) in samples.iter().zip(back) {
                assert!((a - b).abs() < exact, "{kind}: {a} {b}");
            }
        }
        assert!([5, 12, 28, 32, 33, 40, -1, 99].iter().all(|k| Sample::of(*k).is_none()));
    }

    #[test]
    fn the_bytes_are_in_the_right_order() {
        assert_eq!(write(16, &[0.5, -1.0]), [0x00, 0x40, 0x00, 0x80]);
        assert_eq!(write(0, &[0.5]), [0x40, 0x00]);
        assert_eq!(write(17, &[-0.5]), [0x00, 0x00, 0xc0]);
        assert_eq!(write(1, &[-0.5]), [0xc0, 0x00, 0x00]);
        // the sign goes to the top
        assert_eq!(write(27, &[-0.5]), [0x00, 0x00, 0xc0, 0xff]);
        // too loud
        assert_eq!(write(18, &[2.0, -2.0]), [0xff, 0xff, 0xff, 0x7f, 0x00, 0x00, 0x00, 0x80]);
        assert_eq!(write(19, &[1.0]), [0x00, 0x00, 0x80, 0x3f]);
    }
}

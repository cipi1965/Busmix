//! What's in the files. `BUSMIX_KEEP=<folder>` keeps them, for other programs to look at.

use busmix_engine::{Drain, Frame};
use busmix_recorder::*;
use std::f32::consts::TAU;
use std::path::{Path, PathBuf};
use std::time::Duration;

const ALL: [(usize, bool); 6] = [(1, true), (2, true), (4, true), (6, true), (8, true), (8, false)];

fn path(name: &str, kind: Kind) -> PathBuf {
    let folder = std::env::var_os("BUSMIX_KEEP").map_or_else(std::env::temp_dir, PathBuf::from);
    let path = folder.join(format!("busmix-{name}-{}.{}", std::process::id(), kind.extension()));
    let _ = std::fs::remove_file(&path);
    path
}
fn forget(path: &Path) {
    if std::env::var_os("BUSMIX_KEEP").is_none() {
        let _ = std::fs::remove_file(path);
    }
}
/// A tone for each channel, which has 200 Hz more than the one before
fn sound(frame: usize, channel: usize, rate: u32) -> f32 {
    let hz = if channel == 3 { 60.0 } else { 300.0 + 200.0 * channel as f32 };
    (TAU * (hz * (frame % rate as usize) as f32 / rate as f32).fract()).sin() * 0.4
}
/// Records so many frames, as an engine would.
fn record(path: &Path, format: Format, channels: Channels, rate: u32, frames: usize) -> Progress {
    let (recording, mut tap) = Recording::start(path, format, channels, rate).unwrap();
    let pairs = channels.count.div_ceil(2);
    for start in (0..frames).step_by(480) {
        let block: Vec<Frame> = (start..frames.min(start + 480))
            .flat_map(|t| (0..pairs).map(move |p| [sound(t, 2 * p, rate), sound(t, 2 * p + 1, rate)]))
            .collect();
        tap.send(&block, u32::MAX);
        if start % (480 * 100) == 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    recording.finish()
}
fn whole(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

#[test]
fn every_format_is_as_long_as_it_was() {
    for kind in Kind::ALL {
        for quality in kind.qualities() {
            for (count, sides_first) in ALL.into_iter().filter(|(count, _)| kind.fits(*count)) {
                let name = format!("{quality}-{count}{}", if sides_first { "" } else { "b" });
                let (path, format) = (path(&name, kind), Format { kind, quality: *quality });
                let frames = 30_001;
                let done = record(&path, format, Channels { count, sides_first }, 48_000, frames);
                assert_eq!((done.problem, done.missed), (None, Duration::ZERO));
                assert_eq!(done.length, Duration::from_secs_f64(frames as f64 / 48_000.0));
                assert_eq!(done.bytes, whole(&path).len() as u64);
                // MP3 has whole frames
                let by = if kind == Kind::Mp3 { 0.1 } else { 1e-4 };
                let long = length(&path).unwrap();
                assert!((long.as_secs_f64() - done.length.as_secs_f64()).abs() < by, "{name} {kind:?} {long:?}");
                forget(&path);
            }
        }
    }
}

#[test]
fn wav_has_every_sample() {
    for (bits, by) in [(16, 1.6 / 32768.0), (24, 0.51 / 8_388_608.0), (32, 0.0)] {
        for (count, sides_first) in ALL {
            let path = path(&format!("exact-{bits}-{count}-{sides_first}"), Kind::Wav);
            let format = Format { kind: Kind::Wav, quality: bits };
            record(&path, format, Channels { count, sides_first }, 48_000, 5000);
            let file = whole(&path);
            let data = file.windows(4).position(|w| w == b"data").unwrap() + 8;
            let samples: Vec<f32> = file[data..]
                .chunks_exact(bits as usize / 8)
                .map(|b| match *b {
                    [a, b] => i16::from_le_bytes([a, b]) as f32 / 32768.0,
                    [a, b, c] => (i32::from_le_bytes([0, a, b, c]) >> 8) as f32 / 8_388_608.0,
                    _ => f32::from_le_bytes(b.try_into().unwrap()),
                })
                .collect();
            assert_eq!(samples.len(), 5000 * count);
            let order = if count == 8 && sides_first { [0, 1, 2, 3, 6, 7, 4, 5] } else { [0, 1, 2, 3, 4, 5, 6, 7] };
            for (i, sample) in samples.iter().enumerate() {
                let wanted = sound(i / count, order[i % count], 48_000);
                assert!((sample - wanted).abs() <= by, "{bits} bits, sample {i}: {sample} instead of {wanted}");
            }
            forget(&path);
        }
    }
}

/// Decoded elsewhere these are the same as in WAV. Here, how long they are and what they say about the rate.
#[test]
fn flac_has_every_rate() {
    for rate in [44_100, 88_200, 96_000, 176_400, 192_000] {
        let path = path(&format!("rate-{rate}"), Kind::Flac);
        let done = record(&path, Format::of(Kind::Flac), Channels { count: 2, sides_first: true }, rate, 20_000);
        assert_eq!((done.problem, length(&path).unwrap()), (None, done.length));
        let file = whole(&path);
        assert_eq!(u32::from_be_bytes(file[18..22].try_into().unwrap()) >> 12, rate);
        // the first block: 4 bits for its size, and none for the rate
        assert_eq!((file[42], file[44] & 0xf), (0xff, 0));
        forget(&path);
    }
}

/// The level of a tone in a part of a sound, where a sine of 1 has 1
fn level(samples: impl Iterator<Item = f32>, hz: f32, rate: f32) -> f32 {
    let (mut s, mut c, mut count) = (0.0, 0.0, 0);
    for (i, x) in samples.enumerate() {
        let (sin, cos) = (TAU * (hz * i as f32 / rate).fract()).sin_cos();
        (s, c, count) = (s + x * sin, c + x * cos, count + 1);
    }
    2.0 * (s * s + c * c).sqrt() / count as f32
}

#[test]
fn opus_has_each_channel_where_players_look() {
    for (count, sides_first) in ALL {
        for rate in [44_100, 48_000, 96_000] {
            let path = path(&format!("places-{count}-{sides_first}-{rate}"), Kind::Opus);
            let frames = 2 * rate as usize;
            record(&path, Format::of(Kind::Opus), Channels { count, sides_first }, rate, frames);
            assert!((length(&path).unwrap().as_secs_f64() - 2.0).abs() < 1e-3);
            let packets = packets(&whole(&path));
            let (streams, pairs, mapping) = match count {
                1 => (1, 0, vec![0]),
                2 => (1, 1, vec![0, 1]),
                _ => (packets[0][19], packets[0][20], packets[0][21..].to_vec()),
            };
            let mut decoder = opus::MSDecoder::new(48_000, streams, pairs, &mapping).unwrap();
            let mut out = vec![];
            for packet in &packets[2..] {
                let mut part = vec![0.0; 960 * count];
                decoder.decode_float(packet, &mut part, false).unwrap();
                out.extend(part);
            }
            // in the order of RFC 7845
            let order: &[usize] = match (count, sides_first) {
                (6, _) => &[0, 2, 1, 4, 5, 3],
                (8, true) => &[0, 2, 1, 4, 5, 6, 7, 3],
                (8, false) => &[0, 2, 1, 6, 7, 4, 5, 3],
                _ => &[0, 1, 2, 3],
            };
            for (channel, own) in order.iter().copied().enumerate().take(count) {
                let hz = |c: usize| if c == 3 { 60.0 } else { 300.0 + 200.0 * c as f32 };
                let heard = |c| {
                    level(
                        out.iter().skip(channel + 24_000 * count).step_by(count).take(48_000).copied(),
                        hz(c),
                        48_000.0,
                    )
                };
                let level = heard(own);
                assert!((level - 0.4).abs() < 0.03, "{count} at {rate}, channel {channel}: {level}");
                let others = (0..count).filter(|c| *c != own).map(heard).fold(0.0, f32::max);
                assert!(others < 0.02, "{count} at {rate}, channel {channel}: {others} of others");
            }
            forget(&path);
        }
    }
}
fn packets(mut file: &[u8]) -> Vec<Vec<u8>> {
    let (mut all, mut now) = (vec![], vec![]);
    while !file.is_empty() {
        assert_eq!(&file[..4], b"OggS");
        let lengths = file[27..27 + file[26] as usize].to_vec();
        file = &file[27 + lengths.len()..];
        for length in lengths {
            now.extend(&file[..length as usize]);
            file = &file[length as usize..];
            if length < 255 {
                all.push(std::mem::take(&mut now));
            }
        }
    }
    all
}

#[test]
fn what_a_slow_disk_misses_is_silent() {
    let path = path("slow", Kind::Wav);
    let format = Format { kind: Kind::Wav, quality: 32 };
    let (recording, mut tap) =
        Recording::start(&path, format, Channels { count: 2, sides_first: true }, 48_000).unwrap();
    // ten seconds at once, and there's room for four
    for _ in 0..100 {
        tap.send(&[[0.25; 2]; 4800], 1);
    }
    std::thread::sleep(Duration::from_millis(300));
    tap.send(&[[0.5; 2]; 4800], 1);
    let done = recording.finish();
    let file = whole(&path);
    let data = file.windows(4).position(|w| w == b"data").unwrap() + 8;
    let samples: Vec<_> =
        file[data..].as_chunks::<8>().0.iter().map(|b| f32::from_le_bytes(b[..4].try_into().unwrap())).collect();
    assert_eq!(samples.len(), 101 * 4800, "it's as long as what was played");
    assert!(done.missed > Duration::from_secs(4));
    assert!(samples[..4 * 48_000].iter().all(|s| *s == 0.25) && samples[100 * 4800..].iter().all(|s| *s == 0.5));
    forget(&path);
}

#[test]
fn nothing_is_replaced_and_mistakes_are_said() {
    let path = path("there", Kind::Wav);
    std::fs::write(&path, "mine").unwrap();
    let two = Channels { count: 2, sides_first: true };
    assert!(Recording::start(&path, Format::default(), two, 48_000).is_err());
    assert_eq!(whole(&path), b"mine");
    std::fs::remove_file(&path).unwrap();
    let missing = path.join("nowhere").join("x.wav");
    assert!(Recording::start(&missing, Format::default(), two, 48_000).is_err());
    let six = Channels { count: 6, ..two };
    assert!(Recording::start(&path, Format::of(Kind::Mp3), six, 48_000).err().unwrap().contains("1 or 2 channels"));
    assert!(!path.exists() && Format { kind: Kind::Flac, quality: 32 }.check(2).is_err());
}

/// What's there after a crash: nothing ended the file
#[test]
fn files_can_be_opened_before_they_end() {
    std::thread::scope(|all| Kind::ALL.iter().for_each(|kind| drop(all.spawn(|| can_be_opened_early(*kind)))));
}
fn can_be_opened_early(kind: Kind) {
    let path = path("crash", kind);
    let recording = Recording::start(&path, Format::of(kind), Channels { count: 2, sides_first: true }, 48_000);
    let (recording, mut tap) = recording.unwrap();
    for _ in 0..65 {
        tap.send(&[[0.25; 2]; 4800], 1);
        std::thread::sleep(Duration::from_millis(100));
    }
    let copy = path.with_extension(format!("copy.{}", kind.extension()));
    std::fs::copy(&path, &copy).unwrap();
    let long = length(&copy).unwrap().as_secs_f64();
    assert!((4.5..=6.5).contains(&long), "{kind:?} {long}");
    drop(recording);
    [path, copy].iter().for_each(|p| forget(p));
}

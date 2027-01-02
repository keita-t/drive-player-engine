//! The test media and the signal they were made from.
#![allow(dead_code, reason = "every test program uses its own part of this")]

use std::{f64::consts::TAU, fs, io, path::PathBuf, sync::Arc};

use drive_player_engine::{AudioReader, ByteOrigin, ByteSource, LocalFile, MediaError, MediaOpener, PcmBlock};
use drive_player_engine_ffmpeg::FfmpegOpener;

/// How close decoded samples have to be to the signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accuracy {
    /// To the 16th bit.
    Exact,
    /// To the 8th bit.
    Coarse,
    /// As a good lossy codec is.
    Lossy,
    /// As `Lossy`, but for what the decoder itself has to guess. It guesses differently after a seek.
    Noisy,
    /// As a codec for speech is, which makes something of its own out of anything else. Where its frames belong can be seen.
    Speech,
}

/// One file of `fixtures/`, as `manifest.txt` describes it.
#[derive(Clone, Debug)]
pub struct Fixture {
    pub file: String,
    pub rate: u32,
    pub channels: usize,
    /// Where in the signal it begins.
    pub first: u64,
    /// How much of the signal it holds.
    pub frames: u64,
    /// What an encoder put before and after that without the file telling, so that it is played.
    pub lead: u64,
    pub tail: u64,
    /// Whether the file states its length to the frame.
    pub states_length: bool,
    pub accuracy: Accuracy,
}

pub fn directory() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures"))
}

pub fn fixtures() -> Vec<Fixture> {
    let manifest = fs::read_to_string(directory().join("manifest.txt")).unwrap();
    manifest
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let [file, rate, channels, first, frames, lead, tail, length, accuracy] =
                line.split_whitespace().collect::<Vec<_>>().try_into().unwrap();
            Fixture {
                file: file.to_owned(),
                rate: rate.parse().unwrap(),
                channels: channels.parse().unwrap(),
                first: first.parse().unwrap(),
                frames: frames.parse().unwrap(),
                lead: lead.parse().unwrap(),
                tail: tail.parse().unwrap(),
                states_length: match length {
                    "exact" => true,
                    "estimated" => false,
                    other => panic!("unknown length {other}"),
                },
                accuracy: match accuracy {
                    "exact" => Accuracy::Exact,
                    "coarse" => Accuracy::Coarse,
                    "lossy" => Accuracy::Lossy,
                    "noisy" => Accuracy::Noisy,
                    "speech" => Accuracy::Speech,
                    other => panic!("unknown accuracy {other}"),
                },
            }
        })
        .collect()
}

impl Fixture {
    pub fn origin(&self) -> LocalFile {
        LocalFile(directory().join(&self.file))
    }

    pub fn open(&self) -> Box<dyn AudioReader> {
        open(self.origin().source()).unwrap_or_else(|error| panic!("{}: {error}", self.file))
    }

    /// How many frames are played.
    pub fn length(&self) -> u64 {
        self.lead + self.frames + self.tail
    }

    /// The signal where this fixture has it.
    pub fn signal(&self) -> Vec<f32> {
        let stereo = signal(self.rate, self.first, self.frames);
        if self.channels == 2 { stereo } else { stereo.chunks(2).map(|frame| (frame[0] + frame[1]) / 2.0).collect() }
    }
}

/// The signal of `fixtures/generate.py`, in stereo.
pub fn signal(rate: u32, first: u64, frames: u64) -> Vec<f32> {
    (first..first + frames)
        .flat_map(|frame| {
            let t = frame as f64 / f64::from(rate);
            let left = 0.4 * (TAU * (300.0 * t + 1_500.0 * t * t)).sin() + 0.2 * (TAU * 110.0 * t).sin();
            let right =
                0.3 * (TAU * 440.0 * t).sin() * (1.0 - 0.5 * (TAU * 3.0 * t).cos()) + 0.1 * (TAU * 3_000.0 * t).sin();
            [left as f32, right as f32]
        })
        .collect()
}

pub fn open(bytes: Arc<dyn ByteSource>) -> Result<Box<dyn AudioReader>, MediaError> {
    let size = bytes.open()?;
    FfmpegOpener.open(bytes, size)
}

/// Everything `reader` still has.
pub fn read_all(reader: &mut dyn AudioReader) -> Result<Vec<f32>, MediaError> {
    let (mut block, mut all) = (PcmBlock::default(), Vec::new());
    while reader.read(&mut block)? {
        assert!(!block.samples.is_empty(), "a block without frames");
        all.extend_from_slice(&block.samples);
    }
    Ok(all)
}

/// The largest difference between two runs of samples.
pub fn largest_difference(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}

/// How far the difference between two runs is below the second, in dB.
pub fn cleanness(samples: &[f32], signal: &[f32]) -> f64 {
    let power = |values: &mut dyn Iterator<Item = f32>| values.map(|value| f64::from(value).powi(2)).sum::<f64>();
    let error = power(&mut samples.iter().zip(signal).map(|(a, b)| a - b));
    10.0 * (power(&mut signal.iter().copied()) / error).log10()
}

/// A media whose bytes stop coming after `readable` of them.
pub struct BrokenOff {
    pub bytes: Vec<u8>,
    pub readable: u64,
}

impl ByteSource for BrokenOff {
    fn open(&self) -> io::Result<u64> {
        Ok(self.bytes.len() as u64)
    }

    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        if position >= self.readable {
            return Err(io::ErrorKind::ConnectionReset.into());
        }
        let count = buffer.len().min((self.readable - position) as usize);
        buffer[..count].copy_from_slice(&self.bytes[position as usize..][..count]);
        Ok(count)
    }
}

/// An Ogg file with another content of its pages, each of which `change` is given with its number.
pub fn change_pages(mut bytes: Vec<u8>, mut change: impl FnMut(usize, &mut [u8])) -> Vec<u8> {
    let (mut at, mut number) = (0, 0);
    while at < bytes.len() {
        let segments = usize::from(bytes[at + 26]);
        let size = 27 + segments + bytes[at + 27..][..segments].iter().map(|size| usize::from(*size)).sum::<usize>();
        let page = &mut bytes[at..][..size];
        change(number, page);
        // The checksum is one of the page with zeros in its place.
        page[22..26].fill(0);
        let checksum = page.iter().fold(0_u32, |sum, byte| {
            (0..8).fold(sum ^ u32::from(*byte) << 24, |sum, _| sum << 1 ^ if sum >> 31 == 1 { 0x04c1_1db7 } else { 0 })
        });
        page[22..26].copy_from_slice(&checksum.to_le_bytes());
        (at, number) = (at + size, number + 1);
    }
    bytes
}

/// An Ogg file of which the pages with sound begin with the rest of a packet, wherever it is large enough for that. Some packets are
/// even on three pages, of which the one in the middle states no time, as nothing ends there.
pub fn straddle(bytes: &[u8]) -> Vec<u8> {
    const CONTINUED: u8 = 1;
    let mut pages: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)> = Vec::new();
    change_pages(bytes.to_vec(), |number, page| {
        let end = 27 + usize::from(page[26]);
        let (mut header, mut segments, mut content) =
            (page[..26].to_vec(), page[27..end].to_vec(), page[end..].to_vec());
        // All of a packet but its last segment is of full ones.
        let full = segments.iter().take_while(|size| **size == 255).count();
        if number >= 2 && full > 0 {
            let nothing_ends = [&header[..5], &[0], &[0xff; 8], &header[14..]].concat();
            if number == 2 {
                // The headers end with their page.
                pages.push((nothing_ends.clone(), vec![], vec![]));
            }
            let before = pages.last_mut().unwrap();
            let moved = (1 + number % 5).min(full).min(255 - before.1.len());
            before.1.extend(segments.drain(..moved));
            before.2.extend(content.drain(..255 * moved));
            if moved > 0 {
                header[5] |= CONTINUED;
                if number % 2 == 0 && moved < full {
                    let (size, rest) = (segments.remove(0), content.split_off(255));
                    let middle = [&nothing_ends[..5], &[CONTINUED], &nothing_ends[6..]].concat();
                    pages.push((middle, vec![size], std::mem::replace(&mut content, rest)));
                }
            }
        }
        pages.push((header, segments, content));
    });
    let page = |(header, segments, content): (Vec<u8>, Vec<u8>, Vec<u8>)| {
        [header, vec![segments.len().try_into().unwrap()], segments, content].concat()
    };
    change_pages(pages.into_iter().flat_map(page).collect(), |_, _| ())
}

/// An Ogg file as another one, whose stream has this number.
pub fn with_stream(bytes: &[u8], number: u32) -> Vec<u8> {
    change_pages(bytes.to_vec(), |_, page| page[14..18].copy_from_slice(&number.to_le_bytes()))
}

/// An Ogg file with something else beside the sound, as large as pictures: one that takes five pages between two of the sound.
pub fn beside_pictures(bytes: &[u8]) -> Vec<u8> {
    const NUMBER: u32 = 5;
    let (mut headers, mut all) = (Vec::new(), Vec::new());
    change_pages(with_stream(&fs::read(directory().join("vorbis-b.ogg")).unwrap(), NUMBER), |_, page| {
        headers.push(page.to_vec())
    });
    let page = |part: u8| {
        // No time where nothing ends, and the rest of what began before.
        let (time, flags, last) = if part == 4 { (0, 1, 0) } else { (u8::MAX, u8::from(part > 0), 255) };
        let header = [&b"OggS\0"[..], &[flags], &[time; 8], &NUMBER.to_le_bytes(), &[0; 8], &[255]].concat();
        [header, vec![255; 254], vec![last], vec![b'p'; 254 * 255 + usize::from(last)]].concat()
    };
    let picture: Vec<_> = (0..5).flat_map(page).collect();
    change_pages(bytes.to_vec(), |number, page| {
        all.extend_from_slice(page);
        match number {
            0 | 1 => all.extend_from_slice(&headers[number]),
            // By the first pages with sound FFmpeg tells which one that is, and by the last page where it ends.
            4.. if page[5] & 4 == 0 => all.extend_from_slice(&picture),
            _ => {}
        }
    });
    change_pages(all, |_, _| ())
}

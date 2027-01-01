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
}

/// One file of `fixtures/`, as `manifest.txt` describes it.
#[derive(Clone, Debug)]
pub struct Fixture {
    pub file: String,
    pub rate: u32,
    /// Where in the signal it begins.
    pub first: u64,
    pub frames: u64,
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
            let [file, rate, first, frames, accuracy] = line.split_whitespace().collect::<Vec<_>>().try_into().unwrap();
            Fixture {
                file: file.to_owned(),
                rate: rate.parse().unwrap(),
                first: first.parse().unwrap(),
                frames: frames.parse().unwrap(),
                accuracy: match accuracy {
                    "exact" => Accuracy::Exact,
                    "coarse" => Accuracy::Coarse,
                    "lossy" => Accuracy::Lossy,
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

    /// The signal where this fixture has it.
    pub fn signal(&self) -> Vec<f32> {
        signal(self.rate, self.first, self.frames)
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

/// Everything `reader` still has, which has to follow without a break from `frame` on.
pub fn read_from(reader: &mut dyn AudioReader, frame: u64) -> Result<Vec<f32>, MediaError> {
    let channels = reader.info().speakers.len() as u64;
    let (mut block, mut all) = (PcmBlock::default(), Vec::new());
    while reader.read(&mut block)? {
        assert_eq!(block.start, frame + all.len() as u64 / channels, "a block does not follow the one before");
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

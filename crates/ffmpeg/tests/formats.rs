//! What gapless playback and exact positions ask of every format, held against every file in `fixtures/`.

mod common;

use std::{fs, io, sync::Arc};

use common::{Accuracy, BrokenOff, cleanness, fixtures, largest_difference, open, read_all};
use drive_player_engine::{Length, MediaError, PcmBlock, Speaker};

/// A little more than half a step of 16 and of 8 bits.
const HALF_A_STEP_OF_16_BITS: f32 = 0.55 / 32_768.0;
const HALF_A_STEP_OF_8_BITS: f32 = 0.55 / 128.0;

#[test]
fn every_format_gives_back_the_frames_that_went_in_and_no_others() {
    for fixture in fixtures() {
        let mut reader = fixture.open();
        let info = reader.info().clone();
        assert_eq!(info.sample_rate, fixture.rate, "{}", fixture.file);
        let speakers: &[_] =
            if fixture.channels == 2 { &[Speaker::FrontLeft, Speaker::FrontRight] } else { &[Speaker::FrontCenter] };
        assert_eq!(info.speakers, speakers, "{}", fixture.file);
        match info.length {
            Length::Exact(length) if fixture.states_length => assert_eq!(length, fixture.length(), "{}", fixture.file),
            // Two blocks at most: one may not count in full, and one may be there for the delay alone.
            Length::Estimated(length) if !fixture.states_length => {
                assert!(length.abs_diff(fixture.length()) < 2 * 1_152, "{}: {length} frames", fixture.file)
            }
            other => panic!("{}: {other:?}", fixture.file),
        }

        let samples = read_all(&mut *reader).unwrap();
        let signal = fixture.signal();
        assert_eq!(samples.len() / fixture.channels, fixture.length() as usize, "{}", fixture.file);
        // What belongs to the signal if that is taken to begin `lead` frames into the media.
        let from = |lead: u64| &samples[lead as usize * fixture.channels..][..signal.len()];
        let (samples, lead) = (from(fixture.lead), fixture.lead);
        match fixture.accuracy {
            Accuracy::Exact | Accuracy::Coarse => {
                let worst = largest_difference(samples, &signal);
                let half_a_step =
                    if fixture.accuracy == Accuracy::Exact { HALF_A_STEP_OF_16_BITS } else { HALF_A_STEP_OF_8_BITS };
                assert!(worst <= half_a_step, "{}: off by {worst}", fixture.file);
            }
            // One frame out of place alone would bring this below 20 dB.
            Accuracy::Lossy | Accuracy::Noisy => {
                let cleanness = cleanness(samples, &signal);
                assert!(cleanness > 25.0, "{}: only {cleanness:.1} dB clean", fixture.file);
            }
            Accuracy::Speech => {
                let [before, there, after] = [lead - 1, lead, lead + 1].map(|lead| cleanness(from(lead), &signal));
                assert!(there > 3.5, "{}: only {there:.1} dB clean", fixture.file);
                assert!(there > before.max(after) + 2.0, "{}: {before:.1}, {there:.1}, {after:.1} dB", fixture.file);
            }
        }
    }
}

#[test]
fn a_seek_gives_the_same_frames_as_playing_up_to_there() {
    for fixture in fixtures() {
        let all = read_all(&mut *fixture.open()).unwrap();
        let mut reader = fixture.open();
        let end = fixture.length();
        let tolerance = if fixture.accuracy == Accuracy::Noisy { 5e-3 } else { 1e-5 };
        // Back and forth, and each time after having read to the end, so that no target profits from the one before.
        let all_over = (1..16).map(|part| end - end * part / 16 - part);
        let near_the_end = (1..8).map(|part| end - part * 101);
        for target in [end / 2, 0, end - 1, 1, 1_152].into_iter().chain(all_over).chain(near_the_end) {
            let at = reader.seek(target).unwrap_or_else(|error| panic!("{} to frame {target}: {error}", fixture.file));
            assert_eq!(at, target, "{}", fixture.file);
            let rest = read_all(&mut *reader).unwrap_or_else(|error| panic!("{}: {error}", fixture.file));
            let expected = &all[target as usize * fixture.channels..];
            assert_eq!(rest.len(), expected.len(), "{} from frame {target}", fixture.file);
            let worst = largest_difference(&rest, expected);
            assert!(worst < tolerance, "{} from frame {target}: off by {worst}", fixture.file);
        }
    }
}

#[test]
fn past_the_end_there_is_nothing() {
    for fixture in fixtures() {
        let mut reader = fixture.open();
        let end = fixture.length();
        // Where the length is an estimate this is one way to find out.
        for target in [end, end + 1, end + 5_000, end + 1_000_000] {
            let at = reader.seek(target).unwrap_or_else(|error| panic!("{} to frame {target}: {error}", fixture.file));
            assert_eq!(at, end, "{} to frame {target}", fixture.file);
            assert!(!reader.read(&mut PcmBlock::default()).unwrap(), "{} at frame {target}", fixture.file);
        }
        reader.seek(0).unwrap();
        let again = read_all(&mut *reader).unwrap().len() / fixture.channels;
        assert_eq!(again, end as usize, "{} again", fixture.file);
    }
}

#[test]
fn bytes_that_stop_coming_are_a_failure_and_never_an_end() {
    for fixture in fixtures() {
        let bytes = fs::read(common::directory().join(&fixture.file)).unwrap();
        for part in 0..10 {
            let readable = (bytes.len() * part / 10) as u64;
            let source = Arc::new(BrokenOff { bytes: bytes.clone(), readable });
            let outcome = open(source).and_then(|mut reader| {
                let mut block = PcmBlock::default();
                while reader.read(&mut block)? {}
                Ok(())
            });
            match outcome {
                Err(MediaError::Io(error)) => assert_eq!(error.kind(), io::ErrorKind::ConnectionReset),
                other => panic!("{} after {part}0 %: {other:?}", fixture.file),
            }
        }
    }
}

/// What can be read of a damaged media comes one after the other. Nothing is promised about where it belongs, but that it
/// comes to an end.
#[test]
fn a_damaged_stretch_is_passed_over() {
    for fixture in fixtures() {
        let mut bytes = fs::read(common::directory().join(&fixture.file)).unwrap();
        let (size, mut noise) = (bytes.len(), 1_u32);
        // Behind the headers, which are nearly half of the smallest files.
        for byte in &mut bytes[size * 60 / 100..size * 70 / 100] {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (noise >> 24) as u8;
        }
        let readable = size as u64;
        let mut reader = open(Arc::new(BrokenOff { bytes, readable })).unwrap();
        let heard = (read_all(&mut *reader).unwrap().len() / fixture.channels) as u64;
        // The files are so short that a tenth of one can spoil a few blocks of a tenth of a second each.
        let plausible = fixture.length() / 4..=fixture.length() + 4 * 1_152;
        assert!(plausible.contains(&heard), "{}: {heard} frames", fixture.file);
        for target in [fixture.length() / 2, fixture.length() * 9 / 10, 0] {
            reader.seek(target).unwrap_or_else(|error| panic!("{} to frame {target}: {error}", fixture.file));
            read_all(&mut *reader).unwrap();
        }
    }
}

#[test]
fn what_is_no_media_is_refused() {
    for bytes in [vec![], vec![0; 100_000], b"The quick brown fox jumps over the lazy dog.\n".repeat(2_000)] {
        let readable = bytes.len() as u64;
        let outcome = open(Arc::new(BrokenOff { bytes, readable }));
        assert!(matches!(outcome.map(|_| ()), Err(MediaError::Unsupported(_) | MediaError::Corrupt(_))));
    }
}

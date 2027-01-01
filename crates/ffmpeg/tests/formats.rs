//! What gapless playback and exact positions ask of every format, held against every file in `fixtures/`.

mod common;

use std::{fs, io, sync::Arc};

use common::{Accuracy, BrokenOff, cleanness, fixtures, largest_difference, open, read_from};
use drive_player_engine::{ByteOrigin, Length, LocalFile, MediaError, PcmBlock, Speaker};

/// A little more than half a step of 16 and of 8 bits.
const HALF_A_STEP_OF_16_BITS: f32 = 0.55 / 32_768.0;
const HALF_A_STEP_OF_8_BITS: f32 = 0.55 / 128.0;

#[test]
fn every_format_gives_back_the_frames_that_went_in_and_no_others() {
    for fixture in fixtures() {
        let mut reader = fixture.open();
        let info = reader.info().clone();
        assert_eq!(info.sample_rate, fixture.rate, "{}", fixture.file);
        assert_eq!(info.speakers, [Speaker::FrontLeft, Speaker::FrontRight], "{}", fixture.file);
        assert_eq!(info.length, Length::Exact(fixture.frames), "{}", fixture.file);

        let samples = read_from(&mut *reader, 0).unwrap();
        let signal = fixture.signal();
        assert_eq!(samples.len() as u64 / 2, fixture.frames, "{}", fixture.file);
        let worst = largest_difference(&samples, &signal);
        match fixture.accuracy {
            Accuracy::Exact => assert!(worst <= HALF_A_STEP_OF_16_BITS, "{}: off by {worst}", fixture.file),
            Accuracy::Coarse => assert!(worst <= HALF_A_STEP_OF_8_BITS, "{}: off by {worst}", fixture.file),
            // One frame out of place alone would bring this below 20 dB.
            Accuracy::Lossy => {
                let cleanness = cleanness(&samples, &signal);
                assert!(cleanness > 25.0, "{}: only {cleanness:.1} dB clean", fixture.file);
            }
        }
    }
}

#[test]
fn a_seek_gives_the_same_frames_as_playing_up_to_there() {
    for fixture in fixtures() {
        let all = read_from(&mut *fixture.open(), 0).unwrap();
        let mut reader = fixture.open();
        let end = fixture.frames;
        // Back and forth, so that no target profits from the one before.
        for target in [end / 2, 0, end - 1, 1, end / 3, end * 9 / 10, 1_152, end / 5] {
            let at = reader.seek(target).unwrap_or_else(|error| panic!("{} to frame {target}: {error}", fixture.file));
            assert_eq!(at, target, "{}", fixture.file);
            let rest = read_from(&mut *reader, target).unwrap_or_else(|error| panic!("{}: {error}", fixture.file));
            let expected = &all[target as usize * 2..];
            assert_eq!(rest.len(), expected.len(), "{} from frame {target}", fixture.file);
            let worst = largest_difference(&rest, expected);
            assert!(worst < 1e-5, "{} from frame {target}: off by {worst}", fixture.file);
        }
    }
}

#[test]
fn past_the_end_there_is_nothing() {
    for fixture in fixtures() {
        let mut reader = fixture.open();
        for target in [fixture.frames, fixture.frames + 100_000] {
            let at = reader.seek(target).unwrap_or_else(|error| panic!("{} to frame {target}: {error}", fixture.file));
            assert_eq!(at, fixture.frames, "{} to frame {target}", fixture.file);
            assert!(!reader.read(&mut PcmBlock::default()).unwrap(), "{} at frame {target}", fixture.file);
        }
        reader.seek(0).unwrap();
        assert_eq!(read_from(&mut *reader, 0).unwrap().len() as u64, fixture.frames * 2, "{} again", fixture.file);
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

#[test]
fn a_length_that_nothing_states_is_an_estimate() {
    let mut reader = open(LocalFile(common::directory().join("bare.mp3")).source()).unwrap();
    let Length::Estimated(estimate) = reader.info().length else { panic!("{:?}", reader.info().length) };
    let frames = read_from(&mut *reader, 0).unwrap().len() as u64 / 2;
    // What the encoder added is in it: there is no telling how much that is.
    assert!((30_011..30_011 + 4 * 1_152).contains(&frames), "{frames} frames");
    assert!(estimate.abs_diff(frames) < 2 * 1_152, "{estimate} instead of {frames}");

    // Going past the end is one way to find out.
    for past in [1, 5_000, 1_000_000] {
        assert_eq!(reader.seek(frames + past).unwrap(), frames, "{past} frames past the end");
        assert!(!reader.read(&mut PcmBlock::default()).unwrap());
    }
    assert_eq!(reader.seek(frames / 2).unwrap(), frames / 2);
    assert_eq!(read_from(&mut *reader, frames / 2).unwrap().len() as u64 / 2, frames - frames / 2);
}

#[test]
fn what_is_no_media_is_refused() {
    for bytes in [vec![], vec![0; 100_000], b"The quick brown fox jumps over the lazy dog.\n".repeat(2_000)] {
        let readable = bytes.len() as u64;
        let outcome = open(Arc::new(BrokenOff { bytes, readable }));
        assert!(matches!(outcome.map(|_| ()), Err(MediaError::Unsupported(_) | MediaError::Corrupt(_))));
    }
}

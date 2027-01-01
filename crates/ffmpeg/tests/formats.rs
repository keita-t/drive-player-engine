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
            // Two blocks at most: one may not count in full, and one may be there for the delay alone. For AMR, FFmpeg also
            // leaves the first byte of every packet out of the bit rate.
            Length::Estimated(length) if !fixture.states_length => {
                let tolerance = (2 * 1_152).max(fixture.length() / 20);
                assert!(length.abs_diff(fixture.length()) < tolerance, "{}: {length} frames", fixture.file)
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
                // After that the chirp is higher than any voice.
                let second = fixture.rate as usize;
                let [before, there, after] =
                    [lead - 1, lead, lead + 1].map(|lead| cleanness(&from(lead)[..second], &signal[..second]));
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
        // The highest sounds of wideband speech are noise, which is another one after every seek.
        let is_wideband = fixture.accuracy == Accuracy::Speech && fixture.rate == 16_000;
        let tolerance = match fixture.accuracy {
            Accuracy::Noisy => 5e-3,
            Accuracy::Speech if is_wideband => 0.2,
            Accuracy::Speech => 1e-4,
            _ => 1e-5,
        };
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
            if is_wideband && rest.len() > fixture.rate as usize / 10 {
                let cleanness = cleanness(&rest, expected);
                assert!(cleanness > 20.0, "{} from frame {target}: only {cleanness:.1} dB clean", fixture.file);
            }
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
    // Of the shortest one nothing would be left.
    for fixture in fixtures().into_iter().filter(|fixture| fixture.length() > 2 * 1_152) {
        let mut bytes = fs::read(common::directory().join(&fixture.file)).unwrap();
        let (size, mut noise) = (bytes.len(), 1_u32);
        // Behind the headers, which are nearly half of the smallest files.
        for byte in &mut bytes[size * 60 / 100..size * 70 / 100] {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (noise >> 24) as u8;
        }
        let readable = size as u64;
        let mut reader =
            open(Arc::new(BrokenOff { bytes, readable })).unwrap_or_else(|error| panic!("{}: {error}", fixture.file));
        let heard = (read_all(&mut *reader).unwrap().len() / fixture.channels) as u64;
        // The files are so short that a tenth of one can spoil a few blocks of a tenth of a second each. On the other hand
        // noise can look like packets, and those of AMR are as short as one byte.
        let plausible = fixture.length() / 4..=(fixture.length() + 4 * 1_152).max(2 * fixture.length());
        assert!(plausible.contains(&heard), "{}: {heard} frames", fixture.file);
        for target in [fixture.length() / 2, fixture.length() * 9 / 10, 0] {
            reader.seek(target).unwrap_or_else(|error| panic!("{} to frame {target}: {error}", fixture.file));
            read_all(&mut *reader).unwrap();
        }
    }
}

/// Where timestamps say nothing, the frames before a target are counted from the beginning.
#[test]
fn a_seek_does_not_need_timestamps_to_be_right() {
    let fixture = fixtures().into_iter().find(|fixture| fixture.file == "mka-s16-short.mka").unwrap();
    let all = read_all(&mut *fixture.open()).unwrap();
    let mut bytes = fs::read(common::directory().join(&fixture.file)).unwrap();
    // The blocks of Matroska are an identifier, their size in two bytes, the track, and a timestamp of two bytes.
    let blocks: Vec<_> = bytes.windows(4).enumerate().filter(|(_, head)| *head == [0xa3, 0x40, 0x84, 0x81]).collect();
    let timestamps: Vec<_> = blocks.into_iter().map(|(at, _)| at + 5).collect();
    assert_eq!(timestamps.len() as u64, fixture.frames / 32, "one for each block but the last, which is shorter");
    for (block, at) in timestamps.into_iter().enumerate() {
        bytes[at] = bytes[at].wrapping_add((block * 7 % 5) as u8);
    }
    let readable = bytes.len() as u64;
    let mut reader = open(Arc::new(BrokenOff { bytes, readable })).unwrap();
    for target in [fixture.frames / 2, fixture.frames - 1, 0, 1_000] {
        assert_eq!(reader.seek(target).unwrap(), target);
        assert!(read_all(&mut *reader).unwrap() == all[target as usize * 2..], "from frame {target}");
    }
}

#[test]
fn a_media_does_not_have_to_begin_at_zero() {
    let fixture = fixtures().into_iter().find(|fixture| fixture.file == "mka-s16.mka").unwrap();
    let all = read_all(&mut *fixture.open()).unwrap();
    let mut bytes = fs::read(common::directory().join(&fixture.file)).unwrap();
    // The time of the only cluster, in milliseconds, comes after its identifier and its size.
    let at = bytes.windows(3).position(|time| time == [0xe7, 0x81, 0]).unwrap() + 2;
    bytes[at] = 100;
    let readable = bytes.len() as u64;
    let mut reader = open(Arc::new(BrokenOff { bytes, readable })).unwrap();
    for target in [0, 1, 4_500, 2_000] {
        assert_eq!(reader.seek(target).unwrap(), target);
        assert!(read_all(&mut *reader).unwrap() == all[target as usize * 2..], "from frame {target}");
    }
}

#[test]
fn the_length_of_another_stream_is_not_taken_for_this_one() {
    let mut bytes = fs::read(common::directory().join("mka-two.mka")).unwrap();
    let tags: Vec<_> = bytes.windows(8).enumerate().filter(|(_, tag)| tag == b"DURATION").map(|(at, _)| at).collect();
    assert_eq!(tags.len(), 2, "one for each stream");
    for at in tags {
        bytes[at] = b'X';
    }
    let readable = bytes.len() as u64;
    let reader = open(Arc::new(BrokenOff { bytes, readable })).unwrap();
    assert_eq!(reader.info().length, Length::Unknown, "nothing tells it");
}

#[test]
fn what_is_no_media_is_refused() {
    for bytes in [vec![], vec![0; 100_000], b"The quick brown fox jumps over the lazy dog.\n".repeat(2_000)] {
        let readable = bytes.len() as u64;
        let outcome = open(Arc::new(BrokenOff { bytes, readable }));
        assert!(matches!(outcome.map(|_| ()), Err(MediaError::Unsupported(_) | MediaError::Corrupt(_))));
    }
}

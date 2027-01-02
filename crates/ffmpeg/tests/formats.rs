//! What gapless playback and exact positions ask of every format, held against every file in `fixtures/`.

mod common;

use std::{fs, io, sync::Arc};

use common::{Accuracy, BrokenOff, cleanness, fixtures, largest_difference, open, read_all};
use drive_player_engine::{Length, MediaError, PcmBlock, Seeking, Speaker};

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
        let others = [end / 2, 0, end - 1, 1, 1_152, 3_000.min(end - 1)];
        for target in others.into_iter().chain(all_over).chain(near_the_end) {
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

/// The fixtures are so short that to get to any place in them all before it is read. Here it is not.
#[test]
fn a_seek_to_a_calculated_place_gives_the_same_frames() {
    for (file, head) in [("bare.ac3", 0), ("bare.eac3", 0), ("bare.amr", 6)] {
        let fixture = fixtures().into_iter().find(|fixture| fixture.file == file).unwrap();
        let bytes = fs::read(common::directory().join(file)).unwrap();
        let bytes = [&bytes[..head], &bytes[head..].repeat(600_000 / bytes.len())].concat();
        let readable = bytes.len() as u64;
        let source = Arc::new(BrokenOff { bytes, readable });
        let all = read_all(&mut *open(source.clone()).unwrap()).unwrap();
        let frames = (all.len() / fixture.channels) as u64;
        for target in [frames / 3, frames / 2 + 1, frames * 9 / 10, frames - 1_000] {
            let mut reader = open(source.clone()).unwrap();
            assert_eq!(reader.seek(target).unwrap(), target, "{file}");
            let rest = read_all(&mut *reader).unwrap();
            let expected = &all[target as usize * fixture.channels..];
            assert_eq!(rest.len(), expected.len(), "{file} from frame {target}");
            let worst = largest_difference(&rest, expected);
            assert!(worst < 1e-4, "{file} from frame {target}: off by {worst}");
        }
        // Behind the end, where it would also be calculated, there is nothing.
        assert_eq!(open(source).unwrap().seek(frames + 10_000).unwrap(), frames, "{file}");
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

/// Where a block ends before its time, as where two files were put together, the later ones are not where they would be.
#[test]
fn a_seek_goes_to_the_right_frame_after_a_shorter_block() {
    let fixture = fixtures().into_iter().find(|fixture| fixture.file == "mka-s16.mka").unwrap();
    let mut bytes = fs::read(common::directory().join(&fixture.file)).unwrap();
    // A block of Matroska is an identifier, its size in two bytes, the track, a timestamp of two bytes, and one more byte.
    let blocks: Vec<_> = (0..bytes.len() - 4).filter(|at| bytes[*at..][..4] == [0xa3, 0x44, 0x04, 0x81]).collect();
    assert_eq!(blocks.len() as u64, fixture.frames / 256, "one for each but the last, which is shorter");
    const SHORTER: usize = 100;
    let (size, left_over) = (1_028 - 4 * SHORTER as u16, 4 * SHORTER as u16 - 3);
    let end = blocks[8] + 3 + usize::from(size);
    bytes[blocks[8] + 1..][..2].copy_from_slice(&(0x4000 | size).to_be_bytes());
    bytes[end] = 0xec; // What follows is void.
    bytes[end + 1..][..2].copy_from_slice(&(0x4000 | left_over).to_be_bytes());
    for (block, at) in blocks.iter().enumerate().skip(9) {
        let milliseconds = (block * 256 - SHORTER + 24) / 48;
        bytes[at + 4..][..2].copy_from_slice(&(milliseconds as u16).to_be_bytes());
    }

    let readable = bytes.len() as u64;
    let mut reader = open(Arc::new(BrokenOff { bytes, readable })).unwrap();
    let all = read_all(&mut *reader).unwrap();
    let end = all.len() as u64 / 2;
    assert_eq!(end, fixture.frames - SHORTER as u64);
    for target in [end / 2, 0, 3_000, 1_000, 2_900, end - 1] {
        assert_eq!(reader.seek(target).unwrap(), target);
        assert!(read_all(&mut *reader).unwrap() == all[target as usize * 2..], "from frame {target}");
    }
    assert_eq!(reader.seek(end + 1).unwrap(), end);
    assert!(!reader.read(&mut PcmBlock::default()).unwrap());
}

/// An Ogg file as another one, whose stream has this number.
fn with_stream(file: &str, number: u32) -> Vec<u8> {
    let mut bytes = fs::read(common::directory().join(file)).unwrap();
    let mut at = 0;
    while at < bytes.len() {
        let segments = usize::from(bytes[at + 26]);
        let size = 27 + segments + bytes[at + 27..][..segments].iter().map(|size| usize::from(*size)).sum::<usize>();
        let page = &mut bytes[at..][..size];
        page[14..18].copy_from_slice(&number.to_le_bytes());
        // The checksum is one of the page with zeros in its place.
        page[22..26].fill(0);
        let checksum = page.iter().fold(0_u32, |sum, byte| {
            (0..8).fold(sum ^ u32::from(*byte) << 24, |sum, _| sum << 1 ^ if sum >> 31 == 1 { 0x04c1_1db7 } else { 0 })
        });
        page[22..26].copy_from_slice(&checksum.to_le_bytes());
        at += size;
    }
    bytes
}

/// Complete Ogg files behind each other are one file as well. Each has timestamps of its own.
#[test]
fn a_chain_of_recordings_is_one_media() {
    let fixtures = fixtures();
    let of = |file: &str| fixtures.iter().find(|fixture| fixture.file == file).unwrap();
    for files in [
        &["ogg-flac-long.oga", "ogg-flac-a.oga"][..],
        &["ogg-flac-a.oga", "ogg-flac-long.oga"],
        &["ogg-flac-b.oga", "ogg-flac-long.oga", "ogg-flac-a.oga"],
        &["vorbis-long.ogg", "vorbis-a.ogg"],
        // With other settings of the encoder in between, and at the end.
        &["vorbis-a.ogg", "vorbis-low.ogg", "vorbis-long.ogg"],
        &["vorbis-long.ogg", "vorbis-low.ogg"],
        &["opus-long.opus", "opus-a.opus"],
        &["opus-a.opus", "opus-long.opus"],
    ] {
        let bytes: Vec<u8> =
            files.iter().enumerate().flat_map(|(part, file)| with_stream(file, 100 + part as u32)).collect();
        let readable = bytes.len() as u64;
        let mut reader = open(Arc::new(BrokenOff { bytes, readable })).unwrap();
        assert_eq!(reader.info().length, Length::Unknown, "{files:?}: nobody has added them up");
        assert_eq!(reader.info().seeking, Seeking::ReadThrough { estimate: None }, "{files:?}");
        let all = read_all(&mut *reader).unwrap();
        let end = all.len() as u64 / 2;
        let alone: Vec<_> = files.iter().flat_map(|file| read_all(&mut *of(file).open()).unwrap()).collect();
        // Opus begins a little differently after something else, and that is gone after a moment.
        let tolerance = if files[0].starts_with("opus") { 5e-5 } else { 0.0 };
        assert_eq!(all.len(), alone.len(), "{files:?}");
        assert!(largest_difference(&all, &alone) <= tolerance, "{files:?}: each is as it would be alone");
        let seam = of(files[0]).length();
        for target in [seam / 2, end - 1_000, seam - 1, seam, seam + 5_000, end * 2 / 3, 0, end * 9 / 10, end + 1] {
            assert_eq!(reader.seek(target).unwrap(), target.min(end), "{files:?}");
            let rest = read_all(&mut *reader).unwrap();
            let expected = &all[target.min(end) as usize * 2..];
            assert_eq!(rest.len(), expected.len(), "{files:?} from frame {target}");
            assert!(largest_difference(&rest, expected) < 1e-5, "{files:?} from frame {target}");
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

/// That it is also true is seen in `seeking.rs`, for every file.
#[test]
fn what_a_seek_has_to_read_is_told_for_each_file() {
    for (file, expected) in [
        ("amr.3gp", Seeking::Direct),
        ("bare.amr", Seeking::Direct),
        ("mka-ac3.mka", Seeking::Direct),
        ("bare.aac", Seeking::ReadThrough { estimate: None }),
        ("mp3-cbr-a.mp3", Seeking::Direct),
        ("flac-a.flac", Seeking::Search),
        ("mka-flac-a.mka", Seeking::Direct),
    ] {
        let fixture = fixtures().into_iter().find(|fixture| fixture.file == file).unwrap();
        assert_eq!(fixture.open().info().seeking, expected, "{file}");
    }
}

/// To FFmpeg, the list of what is where in a Matroska file is given out with a change. Nothing else may be taken for that.
#[test]
fn sound_that_looks_like_a_list_stays_as_it_is() {
    // A list with one entry, which says that the index is at 0. It is as long as eleven samples.
    let list = [
        0x11,
        0x4d,
        0x9b,
        0x74,
        0x80 | 14,
        0x4d,
        0xbb,
        0x80 | 11,
        0x53,
        0xab,
        0x84,
        0x1c,
        0x53,
        0xbb,
        0x6b,
        0x53,
        0xac,
        0x81,
        0,
        0,
        0,
        0,
    ];
    let heard = list.chunks(2).map(|sample| f32::from(i16::from_le_bytes([sample[0], sample[1]])) / 32_768.0);
    let heard: Vec<_> = heard.collect();
    for file in ["wav-a.wav", "mka-s16.mka"] {
        let fixture = fixtures().into_iter().find(|fixture| fixture.file == file).unwrap();
        let bytes = fs::read(common::directory().join(file)).unwrap();
        let sound = read_all(&mut *fixture.open()).unwrap();
        // Where the samples of some frames are, which is in the part that is read to open the file.
        let coded = |samples: &[f32]| -> Vec<u8> {
            samples.iter().flat_map(|sample| ((sample * 32_768.0) as i16).to_le_bytes()).collect()
        };
        let searched = coded(&sound[2_000..][..heard.len()]);
        let at = bytes.windows(searched.len()).position(|bytes| bytes == searched).unwrap();
        let (mut changed, mut expected) = (bytes, sound);
        changed[at..][..list.len()].copy_from_slice(&list);
        expected[2_000..][..heard.len()].copy_from_slice(&heard);
        let size = changed.len() as u64;
        let source = Arc::new(BrokenOff { bytes: changed, readable: size });
        assert!(read_all(&mut *open(source).unwrap()).unwrap() == expected, "{file}");
    }
}

/// A length that could as well be another one is not stated.
#[test]
fn what_does_not_tell_the_length_is_not_taken_for_it() {
    // Where there are two streams, a tag has the length of each. Who wrote it tells whether it is that or the end, which is
    // not the same where a stream begins late.
    for (file, text, is_known) in
        [("mka-two.mka", "DURATION", false), ("mka-two.mka", "Lavf", true), ("mka-late.mka", "Lavf", false)]
    {
        let mut bytes = fs::read(common::directory().join(file)).unwrap();
        let places: Vec<_> = (0..bytes.len() - 8).filter(|at| bytes[*at..].starts_with(text.as_bytes())).collect();
        assert_eq!(places.len(), 2, "{text} in {file}");
        for at in places {
            bytes[at] = b'X';
        }
        let readable = bytes.len() as u64;
        let reader = open(Arc::new(BrokenOff { bytes, readable })).unwrap();
        assert_eq!(reader.info().length != Length::Unknown, is_known, "{file} without {text}");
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

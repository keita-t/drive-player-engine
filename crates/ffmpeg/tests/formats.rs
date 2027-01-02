//! What gapless playback and exact positions ask of every format, held against every file in `fixtures/`.

mod common;

use std::{
    fs, io,
    sync::{Arc, Mutex},
};

use common::{
    Accuracy, BrokenOff, beside_pictures, change_pages, cleanness, fixtures, largest_difference, open, read_all,
    straddle, with_stream,
};
use drive_player_engine::{AudioReader, ByteSource, Length, MediaError, PcmBlock, Seeking, Speaker};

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

fn file(file: &str) -> Vec<u8> {
    fs::read(common::directory().join(file)).unwrap()
}

fn from_bytes(bytes: &[u8]) -> Result<Box<dyn AudioReader>, MediaError> {
    open(Arc::new(BrokenOff { bytes: bytes.to_vec(), readable: bytes.len() as u64 }))
}

/// These files behind each other, as one whose parts have different numbers. Nor do their timestamps begin at the same one.
fn chain(files: &[Vec<u8>]) -> Vec<u8> {
    let later = |bytes: Vec<u8>, later: u64| {
        change_pages(bytes, |_, page| {
            let time = u64::from_le_bytes(page[6..14].try_into().unwrap());
            page[6..14].copy_from_slice(&if time == 0 { 0 } else { time + later }.to_le_bytes());
        })
    };
    let parts = files.iter().enumerate();
    parts.flat_map(|(part, bytes)| later(with_stream(bytes, 100 + part as u32), part as u64 * 1_000_000)).collect()
}

/// Complete Ogg files behind each other are one file as well. Each has timestamps of its own, and may be encoded in another way.
#[test]
fn a_chain_of_recordings_is_one_media() {
    // As loud again.
    let louder = change_pages(file("opus-b.opus"), |number, page| {
        if number == 0 {
            let gain = page.windows(8).position(|bytes| bytes == b"OpusHead").unwrap() + 16;
            page[gain..][..2].copy_from_slice(&(6 * 256_i16).to_le_bytes());
        }
    });
    assert!(read_all(&mut *from_bytes(&louder).unwrap()).unwrap().iter().any(|sample| *sample > 0.9));
    for files in [
        vec![file("ogg-flac-long.oga"), file("ogg-flac-a.oga")],
        vec![file("ogg-flac-b.oga"), file("ogg-flac-long.oga"), file("ogg-flac-a.oga")],
        vec![file("ogg-flac-a.oga"), file("ogg-flac-s24.oga"), file("ogg-flac-b.oga")],
        vec![file("vorbis-a.ogg"), file("vorbis-low.ogg"), file("vorbis-long.ogg")],
        vec![file("vorbis-long.ogg"), file("vorbis-low.ogg")],
        vec![file("opus-long.opus"), file("opus-a.opus")],
        vec![file("opus-a.opus"), louder, file("opus-long.opus")],
        vec![file("vorbis-a.ogg"), file("ogg-flac-a.oga")],
    ] {
        let alone: Vec<_> = files.iter().map(|file| read_all(&mut *from_bytes(file).unwrap()).unwrap()).collect();
        let (seam, alone) = (alone[0].len() / 2, alone.concat());
        let end = alone.len() / 2;
        let bytes = chain(&files);
        let mut reader = from_bytes(&bytes).unwrap();
        let case = format!("{} files, {} frames", files.len(), end);
        assert_eq!(reader.info().length, Length::Unknown, "{case}: nobody has added them up");
        assert_eq!(reader.info().seeking, Seeking::ReadThrough { estimate: None }, "{case}");
        assert!(read_all(&mut *reader).unwrap() == alone, "{case}: each is as it would be alone");
        assert!(!reader.read(&mut PcmBlock::default()).unwrap(), "{case}: it is still over");

        // With all of it known, and with nothing.
        let (near, all_over) = ([seam - 1, seam, seam + 1, seam + 5_000, 0], (1..6).map(|part| end * part / 6));
        for target in near.into_iter().chain(all_over).chain([end - 1, end, end + 1, end + 1_000_000]) {
            for reader in [&mut reader, &mut from_bytes(&bytes).unwrap()] {
                assert_eq!(reader.seek(target as u64).unwrap() as usize, target.min(end), "{case}");
                let rest = read_all(&mut **reader).unwrap();
                let expected = &alone[2 * target.min(end)..];
                assert_eq!(rest.len(), expected.len(), "{case}, from {target}");
                assert!(largest_difference(&rest, expected) < 1e-5, "{case}, from {target}");
            }
        }
    }
}

/// Parts with the same number cannot be told from each other. If they are of one kind what is heard is the same as if they were.
#[test]
fn what_is_taken_for_one_recording_is_heard_all_the_same() {
    for name in ["opus-long.opus", "ogg-flac-long.oga"] {
        let sound = read_all(&mut *from_bytes(&file(name)).unwrap()).unwrap();
        let bytes = [1, 2, 1].map(|number| with_stream(&file(name), number)).concat();
        let (size, source) = (bytes.len(), Arc::new(Counted(bytes, Mutex::default())));
        let heard = read_all(&mut *open(source.clone()).unwrap()).unwrap();
        assert_eq!(heard.len(), 3 * sound.len(), "{name}");
        for part in heard.chunks(sound.len()) {
            assert!(largest_difference(part, &sound) < 0.02, "{name}");
        }
        let read = *source.1.lock().unwrap();
        assert!(read <= size + 65_536, "{read} of the {size} bytes of {name}");
    }
}

/// Where a recording has less sound than it says, the next one follows all the same.
#[test]
fn a_recording_can_be_shorter_than_it_says() {
    const MISSING: usize = 3_000;
    let (first, last) = (file("ogg-flac-b.oga"), file("ogg-flac-long.oga"));
    let short = change_pages(file("ogg-flac-a.oga"), |_, page| {
        let time: &mut [u8; 8] = (&mut page[6..14]).try_into().unwrap();
        if u64::from_le_bytes(*time) == 30_011 {
            *time = (30_011 + MISSING as u64).to_le_bytes();
        }
    });
    let bytes = chain(&[first, short, last]);
    let mut reader = from_bytes(&bytes).unwrap();
    let all = read_all(&mut *reader).unwrap();
    let (seam, end) = (22_222 + 30_011, all.len() / 2);
    assert_eq!(end, seam + 177_634);
    // The numbers are those that the frames had when they were played.
    for target in [end - 1_000, seam - 1, seam, seam + MISSING, 100, 22_222, end] {
        assert_eq!(reader.seek(target as u64).unwrap() as usize, target);
        assert!(read_all(&mut *reader).unwrap() == all[2 * target..], "from {target}");
    }
    // Before anybody knows that something is missing, the next recording is where that would be.
    for target in [seam + 1, seam + MISSING - 1] {
        let mut reader = from_bytes(&bytes).unwrap();
        assert_eq!(reader.seek(target as u64).unwrap() as usize, target);
        assert!(read_all(&mut *reader).unwrap() == all[2 * target..], "from {target}, which is not there");
    }
}

/// The sound of a film has pictures beside it, which are no recording of their own.
#[test]
fn streams_side_by_side_are_no_chain() {
    let split = |bytes: &[u8]| {
        let (mut begin, mut rest) = (Vec::new(), Vec::new());
        change_pages(bytes.to_vec(), |number, page| {
            if number == 0 { &mut begin } else { &mut rest }.extend_from_slice(page)
        });
        (begin, rest)
    };
    let (first, second) = (split(&file("ogg-flac-a.oga")), split(&with_stream(&file("vorbis-b.ogg"), 5)));
    let mut reader = from_bytes(&[first.0, second.0, first.1, second.1].concat()).unwrap();
    assert_eq!(reader.info().length, Length::Exact(30_011));
    assert!(read_all(&mut *reader).unwrap() == read_all(&mut *from_bytes(&file("ogg-flac-a.oga")).unwrap()).unwrap());
    // Nor is one that does not begin with a page, as where there is a tag of another format in front.
    let tagged = [&b"ID3\x03\0\0\0\0\0\x40"[..], &[0; 64], &file("ogg-flac-a.oga")].concat();
    assert_eq!(from_bytes(&tagged).unwrap().info().length, Length::Exact(30_011));
}

/// As where a recorder was stopped when the next title had just begun.
#[test]
fn a_recording_without_sound_is_passed_over() {
    let header = |file: &[u8]| {
        let mut end = 0;
        change_pages(file.to_vec(), |number, page| end += if number < 2 { page.len() } else { 0 });
        file[..end].to_vec()
    };
    // Or all of it is what comes before the sound.
    let mut end = 0;
    change_pages(file("opus-b.opus"), |_, page| end = u64::from_le_bytes(page[6..14].try_into().unwrap()));
    let all_before = change_pages(file("opus-b.opus"), |number, page| {
        if number == 0 {
            let delay = page.windows(8).position(|bytes| bytes == b"OpusHead").unwrap() + 10;
            page[delay..][..2].copy_from_slice(&(end as u16).to_le_bytes());
        }
    });
    assert!(matches!(from_bytes(&all_before), Err(MediaError::Corrupt(_))));
    let (first, last, opus) = (file("vorbis-a.ogg"), file("vorbis-b.ogg"), file("opus-a.opus"));
    let sound = |bytes: &[u8]| read_all(&mut *from_bytes(bytes).unwrap()).unwrap();
    for (files, alone) in [
        (vec![first.clone(), header(&last)], sound(&first)),
        (vec![first.clone(), header(&first), last.clone()], [sound(&first), sound(&last)].concat()),
        (vec![opus.clone(), all_before.clone(), opus.clone()], sound(&opus).repeat(2)),
        (vec![all_before.clone(), opus.clone(), all_before], sound(&opus)),
    ] {
        let mut reader = from_bytes(&chain(&files)).unwrap();
        assert!(read_all(&mut *reader).unwrap() == alone);
        let end = alone.len() as u64 / 2;
        for target in [end + 5, end, 1_000] {
            assert_eq!(reader.seek(target).unwrap(), target.min(end));
            assert_eq!(reader.info().seeking, Seeking::Search, "everything was looked at");
            assert_eq!(read_all(&mut *reader).unwrap().len() as u64 / 2, end - target.min(end));
        }
    }
}

#[test]
fn a_recording_that_does_not_fit_is_a_failure() {
    let mut reader = from_bytes(&chain(&[file("vorbis-a.ogg"), file("opus-a.opus")])).unwrap();
    assert!(matches!(read_all(&mut *reader), Err(MediaError::Unsupported(_))), "its rate is another one");
    // And bytes that do not come are no end.
    let bytes = chain(&[file("vorbis-a.ogg"), file("vorbis-long.ogg")]);
    let readable = file("vorbis-a.ogg").len() as u64 + 10_000;
    let outcome = open(Arc::new(BrokenOff { bytes, readable })).and_then(|mut reader| read_all(&mut *reader));
    assert!(matches!(outcome, Err(MediaError::Io(_))));
}

/// Packets can go on from one page to the next.
#[test]
fn it_makes_no_difference_where_the_pages_of_ogg_end() {
    for fixture in fixtures().into_iter().filter(|fixture| file(&fixture.file).starts_with(b"OggS")) {
        let bytes = straddle(&file(&fixture.file));
        let all = read_all(&mut *fixture.open()).unwrap();
        let mut reader = from_bytes(&bytes).unwrap();
        assert_eq!(reader.info().length, Length::Exact(fixture.length()), "{}", fixture.file);
        assert!(read_all(&mut *reader).unwrap() == all, "{}", fixture.file);
        let end = fixture.length();
        for target in (0..20).map(|part| end * part / 20 + part).chain([end - 1]) {
            assert_eq!(reader.seek(target).unwrap(), target, "{}", fixture.file);
            let rest = read_all(&mut *reader).unwrap();
            assert_eq!(rest.len(), all.len() - 2 * target as usize, "{} from {target}", fixture.file);
            assert!(largest_difference(&rest, &all[2 * target as usize..]) < 1e-5, "{} from {target}", fixture.file);
        }
    }
}

/// A file of Opus with this behind the tags, where anything can be, even another file.
fn with_tag(bytes: &[u8], inside: &[u8]) -> Vec<u8> {
    let mut pages = Vec::new();
    change_pages(bytes.to_vec(), |_, page| pages.push(page.to_vec()));
    let tags = [&pages[1][27 + usize::from(pages[1][26])..], inside].concat();
    let (full, rest) = (tags.len() / 255, tags.len() % 255);
    let header = [&pages[1][..26], &[full as u8 + 1], &vec![255; full], &[rest as u8]].concat();
    change_pages([&pages[0], &[header, tags].concat(), &pages[2..].concat()].map(|part| &part[..]).concat(), |_, _| ())
}

#[test]
fn a_file_inside_of_a_tag_makes_no_chain() {
    let (bytes, other) = (file("opus-a.opus"), with_stream(&file("opus-b.opus"), 7));
    for inside in [&other[..], &other[..100], &[&b"OggS"[..], &[0; 23]].concat()] {
        let mut reader = from_bytes(&with_tag(&bytes, inside)).unwrap();
        let (info, alone) = (reader.info(), from_bytes(&bytes).unwrap().info().clone());
        assert_eq!((info.length, info.seeking), (alone.length, Seeking::Search));
        assert!(read_all(&mut *reader).unwrap() == read_all(&mut *from_bytes(&bytes).unwrap()).unwrap());
    }
}

/// Nor does it hide where a recording ends, not even if its stream has the number of another recording.
#[test]
fn a_file_inside_of_a_tag_is_not_taken_for_a_recording() {
    let (first, last) = (file("opus-a.opus"), file("opus-long.opus"));
    let alone = [&first, &last].map(|file| read_all(&mut *from_bytes(file).unwrap()).unwrap()).concat();
    // Those of the recordings are 100 and 101.
    for number in [100, 101, 7] {
        let inside = with_stream(&file("opus-b.opus"), number);
        // Somewhere it is in the way of whoever looks for the end.
        for before in (0..48_000).step_by(2_000) {
            let tagged = with_tag(&last, &[&vec![0; before][..], &inside].concat());
            let heard = from_bytes(&chain(&[first.clone(), tagged])).and_then(|mut reader| read_all(&mut *reader));
            assert!(heard.unwrap() == alone, "{number}, {before} bytes into the tag");
        }
    }
}

/// What the pages say is no reason to read anything again.
#[test]
fn all_of_an_ogg_file_is_read_once() {
    for name in ["ogg-flac-long.oga", "opus-long.opus", "vorbis-long.ogg"] {
        let all = read_all(&mut *from_bytes(&file(name)).unwrap()).unwrap();
        let (bytes, across) = (file(name), straddle(&file(name)));
        for bytes in [beside_pictures(&across), bytes, across] {
            let (size, source) = (bytes.len(), Arc::new(Counted(bytes, Mutex::default())));
            let mut reader = open(source.clone()).unwrap();
            assert_eq!(reader.info().length, Length::Exact(all.len() as u64 / 2), "{name}");
            assert!(read_all(&mut *reader).unwrap() == all, "{name}");
            // But for the end, which is also read to open it.
            let read = std::mem::take(&mut *source.1.lock().unwrap());
            assert!(read <= size + 65_536, "{read} of the {size} bytes of {name}");
            for part in 0..5 {
                let target = all.len() / 2 * part / 5 + part;
                assert_eq!(reader.seek(target as u64).unwrap(), target as u64, "{name}");
                let rest = read_all(&mut *reader).unwrap();
                assert_eq!(rest.len(), all.len() - 2 * target, "{name} from {target}");
                assert!(largest_difference(&rest, &all[2 * target..]) < 1e-5, "{name} from {target}");
            }
        }
    }
}

/// Bytes that keep count of how many of them are read.
struct Counted(Vec<u8>, Mutex<usize>);

impl ByteSource for Counted {
    fn open(&self) -> io::Result<u64> {
        Ok(self.0.len() as u64)
    }

    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let count = buffer.len().min(self.0.len() - position as usize);
        buffer[..count].copy_from_slice(&self.0[position as usize..][..count]);
        *self.1.lock().unwrap() += count;
        Ok(count)
    }
}

/// How many recordings there are nobody knows before all of them were found. Each takes some reads, which are most of it if they
/// are short.
#[test]
fn no_more_is_read_to_get_far_in_a_chain_than_it_says() {
    for (file, count) in [(file("opus-long.opus"), 60), (file("opus-a.opus"), 200), (file("ogg-flac-long.oga"), 30)] {
        let bytes = chain(&vec![file; count]);
        let (size, source) = (bytes.len(), Arc::new(Counted(bytes, Mutex::default())));
        let mut reader = open(source.clone()).unwrap();
        assert_eq!(reader.info().seeking, Seeking::ReadThrough { estimate: None });
        let read = || std::mem::take(&mut *source.1.lock().unwrap());
        read();
        let end = reader.seek(u64::MAX / 4).unwrap();
        let most = read();
        assert!(most < size * 11 / 10, "{most} of {size} bytes");
        // Now they are all known.
        assert_eq!(reader.info().seeking, Seeking::Search);
        for target in [end / 3, end * 9 / 10] {
            assert_eq!(reader.seek(target).unwrap(), target);
            assert!(reader.read(&mut PcmBlock::default()).unwrap());
            let most = read();
            assert!(most < size / 4, "{most} of {size} bytes, with all of them known");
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

//! Media in which time goes by without any sound, as where a recording was interrupted.

mod common;

use std::{fs, sync::Arc};

use common::{BrokenOff, beside_pictures, change_pages, largest_difference, open, read_all, straddle};
use drive_player_engine::{AudioReader, Length, MediaError, PcmBlock};

/// Files with the sound of a fixture, and a gap.
struct Gap {
    file: &'static str,
    bytes: Vec<u8>,
    /// The frame before which it is, and how long it is.
    at: usize,
    frames: usize,
    /// How much longer or shorter it may be. Timestamps in milliseconds do not tell more.
    tolerance: usize,
}

fn fixture(file: &str) -> Vec<u8> {
    fs::read(common::directory().join(file)).unwrap()
}

fn reader(bytes: &[u8]) -> Box<dyn AudioReader> {
    let readable = bytes.len() as u64;
    open(Arc::new(BrokenOff { bytes: bytes.to_vec(), readable })).unwrap()
}

/// The places at which `pattern` begins.
fn find(bytes: &[u8], pattern: &[u8]) -> Vec<usize> {
    bytes.windows(pattern.len()).enumerate().filter(|(_, window)| *window == pattern).map(|(at, _)| at).collect()
}

/// Adds to the big-endian number in `bytes`.
fn add(bytes: &mut [u8], more: u64) {
    let sum = bytes.iter().fold(0, |sum, byte| sum << 8 | u64::from(*byte)) + more;
    let size = bytes.len();
    bytes.copy_from_slice(&sum.to_be_bytes()[8 - size..]);
}

/// An Ogg file as it is, and with packets that go on from one page to the next.
fn both(bytes: &[u8], case: &str) -> [(Vec<u8>, String); 2] {
    [(bytes.to_vec(), case.to_owned()), (straddle(bytes), format!("{case}, across pages"))]
}

/// Has a Matroska file say that it is so many milliseconds longer.
fn lengthen_matroska(bytes: &mut [u8], milliseconds: u16) {
    let at = find(bytes, &[0x44, 0x89, 0x88])[0] + 3;
    let length = f64::from_be_bytes(bytes[at..][..8].try_into().unwrap()) + f64::from(milliseconds);
    bytes[at..][..8].copy_from_slice(&length.to_be_bytes());
}

/// A Matroska file in whose only cluster the blocks from one on come later.
fn in_a_cluster(from: usize, milliseconds: u16) -> Gap {
    let (file, mut bytes) = ("mka-s16.mka", fixture("mka-s16.mka"));
    lengthen_matroska(&mut bytes, milliseconds);
    // A block is an identifier, its size in two bytes, the track, and a timestamp of two bytes.
    for at in &find(&bytes, &[0xa3, 0x44, 0x04, 0x81])[from..] {
        add(&mut bytes[at + 4..][..2], u64::from(milliseconds));
    }
    // The last block is a shorter one.
    let last = find(&bytes, &[0xa3]).into_iter().rfind(|at| bytes[at + 3] == 0x81 && bytes[at + 1] & 0x40 != 0);
    let last = last.filter(|at| bytes[at + 1..][..2] != [0x44, 0x04]).unwrap();
    add(&mut bytes[last + 4..][..2], u64::from(milliseconds));
    let frames = usize::from(milliseconds) * 48;
    // How timestamps are rounded is learned from the first blocks.
    let is_certain = frames % 256 == 0 && from > 1;
    Gap { file, bytes, at: from * 256, frames, tolerance: if is_certain { 0 } else { 48 } }
}

/// A Matroska file whose clusters from one on come later, and that has an index. Each has one block.
fn between_clusters(from: usize, milliseconds: u16) -> Gap {
    let (file, mut bytes) = ("mka-flac-a.mka", fixture("mka-flac-a.mka"));
    lengthen_matroska(&mut bytes, milliseconds);
    let index = find(&bytes, &[0x1c, 0x53, 0xbb, 0x6b]).pop().unwrap();
    let clusters = find(&bytes, &[0x1f, 0x43, 0xb6, 0x75]);
    // The time of a cluster comes after its checksum.
    let times = clusters.iter().map(|at| at + 4 + bytes[at + 4].leading_zeros() as usize + 1 + 6);
    let points = find(&bytes[index..], &[0xbb]).into_iter().map(|at| index + at + 2).filter(|at| bytes[*at] == 0xb3);
    for times in [times.collect::<Vec<_>>(), points.collect()] {
        assert!(times.len() > from);
        for at in &times[from..] {
            assert_eq!(bytes[at + 1], 0x82, "two bytes of time");
            add(&mut bytes[at + 2..][..2], u64::from(milliseconds));
        }
    }
    let frames = usize::from(milliseconds) * 441 / 10;
    Gap { file, bytes, at: from * 4_096, frames, tolerance: if frames % 4_096 == 0 { 0 } else { 45 } }
}

/// An MP4 file whose packet before `packet` is said to last longer. Each has so many frames.
fn after_a_packet(file: &'static str, packet: u32, size: u32, delay: usize, frames: u32) -> Gap {
    let mut bytes = fixture(file);
    // How many packets there are of which length. Each box has its size before its name.
    let at = find(&bytes, b"stts")[0];
    let old = bytes[at - 4..][..4].iter().fold(0, |sum, byte| sum << 8 | usize::from(*byte));
    let number = |at: usize| u32::from_be_bytes(bytes[at..][..4].try_into().unwrap());
    let mut entries: Vec<_> = (at + 12..at + old - 4).step_by(8).map(|at| (number(at), number(at + 4))).collect();
    assert!(entries[0].0 > packet && entries[0].1 == size);
    let rest = (entries[0].0 - packet, size);
    entries.splice(..1, [(packet - 1, size), (1, size + frames), rest]);
    let numbers = [0, entries.len() as u32].into_iter().chain(entries.iter().flat_map(|entry| [entry.0, entry.1]));
    let table: Vec<u8> = numbers.flat_map(u32::to_be_bytes).collect();
    let more = table.len() + 8 - old;
    bytes.splice(at + 4..at + old - 4, table);
    for name in [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stts"] {
        let at = find(&bytes, name)[0];
        add(&mut bytes[at - 4..][..4], more as u64);
    }
    // Where each of these says how long it is.
    for (name, place) in [(b"mvhd", 20), (b"mdhd", 20), (b"tkhd", 24), (b"elst", 12)] {
        let at = find(&bytes, name)[0];
        add(&mut bytes[at + place..][..4], u64::from(frames));
    }
    Gap { file, bytes, at: (packet * size) as usize - delay, frames: frames as usize, tolerance: 0 }
}

/// An MP4 file whose fragments from one on come later.
fn between_fragments(from: usize, at: usize, frames: usize) -> Gap {
    let (file, mut bytes) = ("fmp4-flac.mp4", fixture("fmp4-flac.mp4"));
    // At the end there is an index of them, which is not needed.
    bytes.truncate(find(&bytes, b"mfra")[0] - 4);
    for place in &find(&bytes, b"tfdt")[from..] {
        add(&mut bytes[place + 8..][..8], frames as u64);
    }
    Gap { file, bytes, at, frames, tolerance: 0 }
}

/// An Ogg file whose pages from one on end later. The first frame has the number `first`.
fn between_pages(file: &'static str, from: usize, first: usize, frames: usize) -> Gap {
    let mut end = 0;
    let bytes = change_pages(fixture(file), |number, page| {
        let position: &mut [u8; 8] = (&mut page[6..14]).try_into().unwrap();
        let old = u64::from_le_bytes(*position);
        if number < from {
            end = old as usize;
        } else {
            *position = (old + frames as u64).to_le_bytes();
        }
    });
    Gap { file, bytes, at: end - first, frames, tolerance: 0 }
}

/// An Ogg file with other times on its pages with sound, each from its number and what it was.
fn retimed(bytes: Vec<u8>, time: impl Fn(usize, u64) -> u64) -> Vec<u8> {
    change_pages(bytes, |number, page| {
        let old = u64::from_le_bytes(page[6..14].try_into().unwrap());
        // There is none where nothing ends.
        if number >= 2 && old != u64::MAX {
            page[6..14].copy_from_slice(&time(number, old).to_le_bytes());
        }
    })
}

/// An Ogg file with its sound on so many pages. The last one has all that the first ones do not.
fn on_pages(count: usize, file: &str) -> Vec<u8> {
    let (mut before, mut segments, mut content, mut last) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    change_pages(fixture(file), |number, page| {
        if number < 2 + count - 1 {
            before.extend_from_slice(page);
            return;
        }
        let end = 27 + usize::from(page[26]);
        segments.extend_from_slice(&page[27..end]);
        content.extend_from_slice(&page[end..]);
        last = page[..26].to_vec();
    });
    last.push(segments.len().try_into().unwrap());
    change_pages([before, last, segments, content].concat(), |_, _| ())
}

/// The ways to get to a frame.
#[derive(Clone, Copy, Debug)]
enum Way {
    Seek,
    Near,
    /// How it goes on after the output was lost.
    Back,
}

/// Goes to `frame`, which all of them lead to, as nothing has to be estimated.
fn go(reader: &mut dyn AudioReader, way: Way, frame: usize) {
    let frame = frame as u64;
    let at = match way {
        Way::Seek => reader.seek(frame),
        Way::Near => reader.seek_near(frame).map(|landing| if landing.is_estimated { u64::MAX } else { landing.frame }),
        Way::Back => reader.resume(frame),
    };
    assert_eq!(at.unwrap(), frame, "{way:?}");
}

fn all() -> Vec<Gap> {
    vec![
        // One of a whole number of blocks, and another one.
        in_a_cluster(9, 1_200),
        in_a_cluster(9, 1_000),
        in_a_cluster(1, 1_200),
        between_clusters(4, 40_960),
        between_clusters(4, 1_000),
        after_a_packet("alac-a.m4a", 3, 4_096, 0, 50_000),
        after_a_packet("aac-a.m4a", 12, 1_024, 1_024, 50_000),
        after_a_packet("aac-a.m4a", 12, 1_024, 1_024, 4_410),
        // Its decoder settles in less time than what is taken for a gap.
        after_a_packet("mp4-eac3.mp4", 10, 1_536, 256, 50_000),
        after_a_packet("aac-a.m4a", 1, 1_024, 1_024, 50_000),
        between_fragments(1, 12_288, 50_000),
        between_fragments(2, 24_576, 2_000_000),
        between_pages("ogg-flac-a.oga", 4, 0, 50_000),
        // Before the last one.
        between_pages("ogg-flac-a.oga", 5, 0, 50_000),
        between_pages("ogg-flac-long.oga", 4, 0, 50_000),
        between_pages("opus-a.opus", 5, 312, 50_000),
        between_pages("opus-long.opus", 4, 312, 50_000),
        between_pages("vorbis-a.ogg", 5, 0, 50_000),
        between_pages("vorbis-long.ogg", 4, 0, 50_000),
    ]
}

/// Checks that seeks lead to what is heard when `bytes` are played through, and returns that.
fn heard(bytes: &[u8], case: &str) -> Vec<f32> {
    let mut reader = reader(bytes);
    let all = read_all(&mut *reader).unwrap();
    let end = all.len() / 2;
    for (number, target) in (0..12).map(|part| end * part / 12 + part).chain([end - 1]).enumerate() {
        go(&mut *reader, [Way::Seek, Way::Near, Way::Back][number % 3], target);
        let rest = read_all(&mut *reader).unwrap();
        assert_eq!(rest.len(), all.len() - 2 * target, "{case}, from {target}");
        assert!(largest_difference(&rest, &all[2 * target..]) < 1e-5, "{case}, from {target}");
    }
    all
}

/// As where nothing is sent while nobody speaks.
#[test]
fn there_can_be_as_many_gaps_as_packets() {
    let mut bytes = fixture("mka-s16.mka");
    lengthen_matroska(&mut bytes, 18 * 400);
    for (block, at) in find(&bytes, &[0xa3, 0x44, 0x04, 0x81]).into_iter().enumerate() {
        add(&mut bytes[at + 4..][..2], block as u64 * 400);
    }
    let sound = read_all(&mut *reader(&fixture("mka-s16.mka"))).unwrap();
    let heard = heard(&bytes, "400 ms after each block");
    for block in 0..18_usize {
        // Of the milliseconds of the first ones nobody knows yet how they are rounded.
        let about = 2 * block * (256 + 400 * 48);
        let at = (about.saturating_sub(96)..about + 96)
            .step_by(2)
            .find(|at| heard[*at..].starts_with(&sound[2 * block * 256..][..512]));
        assert!(at.is_some(), "block {block}");
    }

    // The decoder needs several packets to settle, and there is only silence between them.
    let gap = after_a_packet("aac-a.m4a", 12, 1_024, 1_024, 20_000);
    let mut bytes = gap.bytes;
    let at = find(&bytes, b"stts")[0];
    // All but the first and the last ones take longer than they have sound.
    bytes[at + 12..][..24].copy_from_slice(&[2, 1_024, 20, 11_024, 9, 1_024].map(u32::to_be_bytes).concat());
    for (name, place) in [(b"mvhd", 20), (b"mdhd", 20), (b"tkhd", 24), (b"elst", 12)] {
        let at = find(&bytes, name)[0];
        add(&mut bytes[at + place..][..4], 180_000);
    }
    assert_eq!(heard_frames(&bytes, "10,000 frames after many packets"), 30_011 + 200_000);
}

fn heard_frames(bytes: &[u8], case: &str) -> usize {
    heard(bytes, case).len() / 2
}

/// What cannot be decoded takes its time as well, if it is more than a moment.
#[test]
fn what_is_damaged_leaves_a_gap() {
    let bytes = fixture("alac-a.m4a");
    let sound = read_all(&mut *reader(&bytes)).unwrap();
    let table = find(&bytes, b"stsz")[0] + 16;
    let sizes = (0..8).map(|packet| u32::from_be_bytes(bytes[table + 4 * packet..][..4].try_into().unwrap()) as usize);
    let sizes: Vec<_> = sizes.collect();
    let start = find(&bytes, b"mdat")[0] + 4;
    for (packets, is_gap) in [(3..5, true), (3..4, false), (0..2, true)] {
        let mut damaged = bytes.clone();
        let place = |packet: usize| start + sizes[..packet].iter().sum::<usize>();
        damaged[place(packets.start)..place(packets.end)].fill(0xff);
        let heard = if is_gap { heard(&damaged, "damaged") } else { read_all(&mut *reader(&damaged)).unwrap() };
        let (from, to) = (2 * 4_096 * packets.start, 2 * 4_096 * packets.end);
        let nothing = if is_gap { vec![0.0; to - from] } else { vec![] };
        assert!(heard == [&sound[..from], &nothing, &sound[to..]].concat(), "{packets:?}: {}", heard.len() / 2);
    }
    // A page of Ogg has a checksum, and is left out as a whole. There is one packet on each in one of these files, and many in the other.
    for file in ["ogg-flac-long.oga", "ogg-flac-s24.oga"] {
        let bytes = fixture(file);
        let sound = read_all(&mut *reader(&bytes)).unwrap();
        // Where each page begins, and the frame that it does not begin before.
        let mut pages = vec![(0, 0)];
        change_pages(bytes.clone(), |number, page| {
            pages.push((pages[number].0 + page.len(), u64::from_le_bytes(page[6..14].try_into().unwrap()) as usize));
        });
        for number in [3, 4] {
            let mut damaged = bytes.clone();
            damaged[pages[number].0 + 2_000] ^= 1;
            let (from, to) = (2 * pages[number].1, 2 * pages[number + 1].1);
            let expected = [&sound[..from], &vec![0.0; to - from], &sound[to..]].concat();
            assert!(heard(&damaged, file) == expected, "page {number} of {file}");
        }
    }
}

/// A recording of a broadcast begins anywhere in it, with the time that went by before.
#[test]
fn what_was_before_the_beginning_is_no_gap() {
    for file in ["ogg-flac-long.oga", "vorbis-long.ogg", "opus-long.opus", "ogg-flac-a.oga", "vorbis-a.ogg"] {
        for later in [1_u64, 1_000, 5_000, 100_000_000, 1 << 40] {
            let bytes = change_pages(fixture(file), |_, page| {
                let position: &mut [u8; 8] = (&mut page[6..14]).try_into().unwrap();
                let old = u64::from_le_bytes(*position);
                *position = if old == 0 { old } else { old + later }.to_le_bytes();
            });
            let length = reader(&fixture(file)).info().length;
            for (bytes, case) in both(&bytes, &format!("{file} from {later}")) {
                assert_eq!(reader(&bytes).info().length, length, "{case}");
                assert!(heard(&bytes, &case) == read_all(&mut *reader(&fixture(file))).unwrap(), "{case}");
            }
        }
    }
    // A page that says something else than two others is wrong, and there can be a gap behind the first one all the same.
    for file in ["ogg-flac-long.oga", "opus-long.opus", "vorbis-long.ogg"] {
        let (sound, length) = (read_all(&mut *reader(&fixture(file))).unwrap(), reader(&fixture(file)).info().length);
        let mut times = Vec::new();
        change_pages(fixture(file), |_, page| times.push(u64::from_le_bytes(page[6..14].try_into().unwrap())));
        let saying = |later: &dyn Fn(usize) -> u64| {
            change_pages(fixture(file), |number, page| {
                if number >= 2 {
                    page[6..14].copy_from_slice(&(times[number] + later(number)).to_le_bytes());
                }
            })
        };
        let wrong = |page: usize| saying(&move |number| 100_000 + if number == page { 700 } else { 0 });
        for (bytes, case) in [2, 3, 4].into_iter().flat_map(|page| both(&wrong(page), &format!("{file}, page {page}")))
        {
            assert_eq!(reader(&bytes).info().length, length, "{case}");
            assert!(read_all(&mut *reader(&bytes)).unwrap() == sound, "{case}");
        }
        for (bytes, case) in both(&saying(&|number| if number == 2 { 100_000 } else { 150_000 }), file) {
            let first = 2 * (times[2] as usize - if file.ends_with(".opus") { 312 } else { 0 });
            let expected = [&sound[..first], &vec![0.0; 2 * 50_000], &sound[first..]].concat();
            assert!(heard(&bytes, &format!("a gap behind the first page of {case}")) == expected, "{case}");
        }
        // No page with sound ends at zero, though some programs write that on the first one.
        let none = retimed(fixture(file), |number, old| if number == 2 { 0 } else { old + 400_000_000 });
        for (bytes, case) in both(&none, file) {
            assert_eq!(reader(&bytes).info().length, length, "{case}, without a time on the first page");
            assert!(heard(&bytes, &case) == sound, "{case}, without a time on the first page");
        }
        // Also behind others.
        for (bytes, case) in both(&saying(&|number| 50_000 * number.min(4) as u64), file) {
            let [first, second] =
                [2, 3].map(|page| 2 * (times[page] as usize - if file.ends_with(".opus") { 312 } else { 0 }));
            let silence = vec![0.0; 2 * 50_000];
            let expected = [&sound[..first], &silence, &sound[first..second], &silence, &sound[second..]].concat();
            assert!(heard(&bytes, &format!("two gaps behind the first page of {case}")) == expected, "{case}");
        }
        // As where the times were written down from rounded ones.
        for (bytes, case) in both(&saying(&|number| 100_000 + [31, 0, 44, 13][number % 4]), file) {
            assert!(
                read_all(&mut *reader(&bytes)).unwrap()[..sound.len() - 2 * 44] == sound[..sound.len() - 2 * 44],
                "{case}"
            );
            let Length::Exact(length) = reader(&bytes).info().length else { panic!("{case}") };
            assert!(length.abs_diff(sound.len() as u64 / 2) <= 44, "{case}: {length}");
        }
        for (bytes, case) in
            both(&saying(&|number| if number == 2 { 20_000 } else { [31, 0, 44, 13][number % 4] }), file)
        {
            let heard = read_all(&mut *reader(&bytes)).unwrap();
            assert!(
                heard[..sound.len() - 2 * 44] == sound[..sound.len() - 2 * 44],
                "{case}, and the first one is wrong"
            );
            let Length::Exact(length) = reader(&bytes).info().length else { panic!("{case}") };
            assert!(length.abs_diff(sound.len() as u64 / 2) <= 44, "{case}: {length}");
        }
        for wrong in [2, 3, 4] {
            // That the first page is too early could also be a gap behind it.
            let more = |number: usize| match wrong {
                _ if number != wrong => 50_000,
                2 => 70_000,
                _ => 30_000,
            };
            for (bytes, case) in both(&saying(&|number| 50_000 + more(number) + [31, 0, 44, 13][number % 4]), file) {
                let Length::Exact(length) = reader(&bytes).info().length else { panic!("{case}") };
                assert!(length.abs_diff(sound.len() as u64 / 2) <= 44, "{case}, with page {wrong} wrong: {length}");
            }
        }
        // Or both, if the first page is not right.
        let late = |number| if number == 2 { 190_000 } else { 100_000 + if number > 3 { 50_000 } else { 0 } };
        for (bytes, case) in both(&saying(&late), file) {
            let heard = heard(&bytes, &format!("a gap and a wrong first page in {case}"));
            assert_eq!(heard.len(), sound.len() + 2 * 50_000, "{case}, with a gap and a wrong first page");
        }
        // If each of them says something else nobody knows, and then all of it is heard.
        for (bytes, case) in both(&saying(&|number| 1_000 * number as u64), file) {
            // Nor how much of the end is too much.
            let Length::Exact(length) = length else { panic!("{case}") };
            let more = 1_000 * (times.len() as u64 - 1);
            assert_eq!(reader(&bytes).info().length, Length::Exact(length + more), "{case}");
            let heard = read_all(&mut *reader(&bytes)).unwrap();
            assert!(heard.len() >= sound.len(), "{case}, of which each page says something else");
            assert!(heard[..sound.len()] == sound, "{case}, of which each page says something else");
        }
    }
    // Nor is what an encoder put before the sound, however long it is. Opus counts that in.
    const MORE: usize = 5_000 - 312;
    let bytes = change_pages(fixture("opus-long.opus"), |number, page| {
        if number == 0 {
            let at = page.windows(8).position(|bytes| bytes == b"OpusHead").unwrap() + 10;
            page[at..][..2].copy_from_slice(&5_000_u16.to_le_bytes());
        }
    });
    let sound = read_all(&mut *reader(&fixture("opus-long.opus"))).unwrap();
    assert_eq!(reader(&bytes).info().length, Length::Exact((sound.len() / 2 - MORE) as u64));
    assert!(heard(&bytes, "a long delay") == sound[2 * MORE..]);
}

/// What comes before the beginning and a gap behind the first page are both told by the times, and go together.
#[test]
fn what_is_too_much_on_the_first_page_does_not_hide_a_gap() {
    for (file, much, gap) in [
        ("vorbis-long.ogg", 288, 4_410),
        ("vorbis-long.ogg", 288, 50_000),
        ("vorbis-long.ogg", 9_000, 50_000),
        // Then the other pages say the same as if there was neither.
        ("vorbis-long.ogg", 9_000, 9_000),
        ("vorbis-a.ogg", 288, 4_410),
        // The rule for Vorbis was also that for FLAC at first.
        ("ogg-flac-long.oga", 288, 50_000),
    ] {
        let sound = read_all(&mut *reader(&fixture(file))).unwrap();
        let mut times = Vec::new();
        change_pages(fixture(file), |_, page| times.push(u64::from_le_bytes(page[6..14].try_into().unwrap()) as usize));
        let bytes = retimed(fixture(file), |page, old| old - much + if page == 2 { 0 } else { gap });
        let first = 2 * times[2];
        let expected = [&sound[2 * much as usize..first], &vec![0.0; 2 * gap as usize], &sound[first..]].concat();
        for (bytes, case) in both(&bytes, &format!("{much} too much and a gap of {gap} in {file}")) {
            assert_eq!(reader(&bytes).info().length, Length::Exact(expected.len() as u64 / 2), "{case}");
            assert!(heard(&bytes, &case) == expected, "{case}");
        }
        // However long that is.
        let day = 24 * 3_600 * 44_100;
        let bytes = retimed(fixture(file), |page, old| old - much + if page == 2 { 0 } else { day });
        let mut reader = reader(&bytes);
        assert_eq!(reader.info().length, Length::Exact(sound.len() as u64 / 2 - much + day), "{file}");
        for way in [Way::Seek, Way::Near, Way::Back] {
            go(&mut *reader, way, times[2] + (day - much) as usize);
            let rest = read_all(&mut *reader).unwrap();
            assert_eq!(rest.len(), sound.len() - first, "{file}");
            assert!(largest_difference(&rest, &sound[first..]) < 1e-5, "{file}");
        }
    }
    // Also if there is only the last page to tell.
    for (file, much) in [("vorbis-a.ogg", 3_927), ("ogg-flac-a.oga", 1_598), ("ogg-flac-a.oga", 4_166)] {
        let sound = read_all(&mut *reader(&fixture(file))).unwrap();
        let bytes = retimed(on_pages(2, file), |page, old| old - much + if page == 2 { 0 } else { 4_410 });
        let heard = heard(&bytes, file);
        assert_eq!(heard.len() as u64, sound.len() as u64 + 2 * (4_410 - much), "{file}, without {much}");
        assert!(heard[..1_000] == sound[2 * much as usize..][..1_000], "{file}, without {much}");
    }
    // Opus does not allow for that, and nothing is lost.
    let sound = read_all(&mut *reader(&fixture("opus-long.opus"))).unwrap();
    for much in [288, 9_000] {
        let bytes = retimed(fixture("opus-long.opus"), |_, old| old - much);
        assert_eq!(reader(&bytes).info().length, Length::Exact(sound.len() as u64 / 2), "{much} too much of Opus");
        assert!(heard(&bytes, &format!("{much} too much of Opus")) == sound);
        // Nor is there a gap if it is only the first page that says so.
        let bytes = retimed(fixture("opus-long.opus"), |page, old| old - if page == 2 { much } else { 0 });
        assert!(heard(&bytes, &format!("{much} too much on the first page of Opus")) == sound);
    }
}

/// The time of the first page of Vorbis can also be less than there is on it. What is too much is not heard, and comes first.
#[test]
fn what_is_too_much_on_the_first_page_is_not_heard() {
    for (file, much) in
        [("vorbis-long.ogg", 1_u64), ("vorbis-long.ogg", 700), ("vorbis-long.ogg", 9_000), ("vorbis-a.ogg", 700)]
    {
        let bytes = change_pages(fixture(file), |_, page| {
            let time: &mut [u8; 8] = (&mut page[6..14]).try_into().unwrap();
            let old = u64::from_le_bytes(*time);
            *time = old.saturating_sub(much).to_le_bytes();
        });
        let (case, sound) = (format!("{much} of {file}"), read_all(&mut *reader(&fixture(file))).unwrap());
        for (bytes, case) in both(&bytes, &case) {
            assert_eq!(reader(&bytes).info().length, Length::Exact(sound.len() as u64 / 2 - much), "{case}");
            assert!(heard(&bytes, &case) == sound[2 * much as usize..], "{case}");
        }
        // Nothing is missing at the end either if the time of the page before the last one is wrong.
        let mut times = Vec::new();
        change_pages(bytes.clone(), |_, page| times.push(u64::from_le_bytes(page[6..14].try_into().unwrap())));
        let bytes = change_pages(bytes, |number, page| {
            if number == times.len() - 2 {
                page[6..14].copy_from_slice(&(times[number] + 7_000).to_le_bytes());
            }
        });
        assert!(read_all(&mut *reader(&bytes)).unwrap() == sound[2 * much as usize..], "{case}, and a wrong time");
    }
}

/// Of a page that is the first and the last one, what is too much comes last.
#[test]
fn all_on_one_page_begins_at_its_beginning() {
    for file in ["vorbis-a.ogg", "vorbis-b.ogg", "vorbis-low.ogg", "ogg-flac-a.oga", "opus-a.opus", "opus-b.opus"] {
        let bytes = on_pages(1, file);
        let sound = read_all(&mut *reader(&fixture(file))).unwrap();
        assert!(heard(&bytes, file) == sound, "{file}");
        // If it says that it ends before it begins, that cannot be. But Opus can have no sound at all.
        if !file.ends_with(".opus") {
            let all = read_all(&mut *reader(&retimed(bytes, |_, _| 0))).unwrap();
            assert!(all.len() >= sound.len() && all[..sound.len()] == sound, "{file} without an end");
        }
        // It can also begin later, by which it cannot be told how much is too much.
        for later in [1, 1_000, 10_000, 4_000 * 48_000] {
            let bytes = retimed(on_pages(1, file), |_, old| old + later);
            let (heard, case) = (heard(&bytes, file), format!("{file} from {later}"));
            assert_eq!(reader(&bytes).info().length, Length::Exact(heard.len() as u64 / 2), "{case}");
            assert!(heard.len() >= sound.len() && heard[..sound.len()] == sound, "{case}");
            assert!(!file.ends_with(".oga") || heard.len() == sound.len(), "{case}: FLAC has no padding");
        }
    }
}

/// The first frames are the encoder's, and the time at the end says how many of the others are. That can be all of them.
#[test]
fn a_file_without_sound_has_none() {
    let with = |bytes: Vec<u8>, delay: u16| {
        change_pages(bytes, |number, page| {
            if number == 0 {
                let at = page.windows(8).position(|bytes| bytes == b"OpusHead").unwrap() + 10;
                page[at..][..2].copy_from_slice(&delay.to_le_bytes());
            }
        })
    };
    let times = |pages| {
        let mut times = Vec::new();
        change_pages(on_pages(pages, "opus-a.opus"), |_, page| {
            times.push(u64::from_le_bytes(page[6..14].try_into().unwrap()));
        });
        times
    };
    for pages in [1, 2, 3] {
        let first = if pages == 1 { 0 } else { times(pages)[pages] };
        for (delay, end, frames) in [(0, 0, 0), (312, 0, 0), (312, 312, 0), (312, 313, 1), (0, 1, 1), (960, 960, 0)] {
            // The last page does not end before the one before it.
            let (delay, end) = (delay + first, end + first);
            let bytes = retimed(on_pages(pages, "opus-a.opus"), |page, old| if page == pages + 1 { end } else { old });
            let (bytes, case) =
                (with(bytes, delay as u16), format!("{pages} pages, {delay} before the sound, until {end}"));
            let outcome = open(Arc::new(BrokenOff { readable: bytes.len() as u64, bytes }));
            match outcome {
                Err(MediaError::Corrupt(_)) => assert_eq!(frames, 0, "{case}"),
                Ok(mut reader) => assert_eq!(read_all(&mut *reader).unwrap().len(), 2 * frames, "{case}"),
                Err(error) => panic!("{case}: {error}"),
            }
        }
    }
}

/// A file of Vorbis does not say by this that it has no sound, however short it is.
#[test]
fn a_short_file_without_an_end_is_heard() {
    let mut pages = Vec::new();
    change_pages(on_pages(1, "vorbis-a.ogg"), |_, page| pages.push(page.to_vec()));
    let last = pages.pop().unwrap();
    // Only the second packet gives any.
    let (segments, content) = last[27..].split_at(usize::from(last[26]));
    let count =
        segments.iter().scan(0, |packets, size| (*packets < 2).then(|| *packets += usize::from(*size < 255))).count();
    let size: usize = segments[..count].iter().map(|size| usize::from(*size)).sum();
    let short = [&last[..26], &[count as u8], &segments[..count], &content[..size]].concat();
    let bytes = retimed([pages.concat(), short].concat(), |_, _| 0);
    let heard = read_all(&mut *reader(&bytes)).unwrap();
    assert!(!heard.is_empty() && read_all(&mut *reader(&fixture("vorbis-a.ogg"))).unwrap().starts_with(&heard));
}

/// What an encoder puts behind the sound fills up the last packet. The last page tells by saying that it ends before.
#[test]
fn what_is_too_much_on_the_last_page_is_not_heard() {
    for (file, much) in [
        ("opus-a.opus", 300),
        // Only for Opus there can be more of it than a packet.
        ("opus-a.opus", 2_500),
        ("opus-long.opus", 1_000),
        ("vorbis-a.ogg", 700),
        ("vorbis-long.ogg", 1),
        // That of FLAC can be shorter, but it had the same rule as Vorbis at first.
        ("ogg-flac-a.oga", 700),
        ("ogg-flac-long.oga", 1),
    ] {
        let (sound, bytes) = (read_all(&mut *reader(&fixture(file))).unwrap(), ending(file, -much));
        for (bytes, case) in both(&bytes, &format!("{much} of {file}")) {
            let frames = sound.len() - 2 * much as usize;
            assert_eq!(reader(&bytes).info().length, Length::Exact(frames as u64 / 2), "{case}");
            assert!(heard(&bytes, &case) == sound[..frames], "{case}");
        }
    }
    // Otherwise it is the time that is wrong, and all is heard.
    for (file, more) in [("vorbis-a.ogg", -2_500), ("ogg-flac-a.oga", -1_339), ("ogg-flac-a.oga", -5_000)] {
        let sound = read_all(&mut *reader(&fixture(file))).unwrap();
        for (bytes, case) in both(&ending(file, more), &format!("{more} more at the end of {file}")) {
            let mut reader = reader(&bytes);
            let (mut block, mut heard) = (PcmBlock::default(), Vec::new());
            while heard.len() < 2 * sound.len() && reader.read(&mut block).unwrap() {
                heard.extend_from_slice(&block.samples);
            }
            // With the padding, of which there is less than a packet.
            assert!(
                (sound.len()..sound.len() + 2 * 1_024).contains(&heard.len()),
                "{case}: {} frames",
                heard.len() / 2
            );
            assert!(heard[..sound.len()] == sound, "{case}");
        }
    }
}

/// An Ogg file whose last page says that it ends so much later.
fn ending(file: &str, later: i64) -> Vec<u8> {
    change_pages(fixture(file), |_, page| {
        if page[5] & 4 != 0 {
            let time: &mut [u8; 8] = (&mut page[6..14]).try_into().unwrap();
            *time = (i64::from_le_bytes(*time) + later).to_le_bytes();
        }
    })
}

/// Both of it at once: then the time of the last page is closer to where it would begin without the gap.
#[test]
fn a_gap_and_much_padding_are_not_mixed_up() {
    const PADDING: usize = 2_500;
    let (file, mut pages) = ("opus-a.opus", 0);
    change_pages(fixture(file), |_, _| pages += 1);
    let sound = read_all(&mut *reader(&fixture(file))).unwrap();
    let gap = between_pages(file, pages - 2, 312, 4_800);
    let bytes = retimed(gap.bytes, |page, old| old - if page == pages - 1 { PADDING as u64 } else { 0 });
    let (before, after) = sound[..sound.len() - 2 * PADDING].split_at(2 * gap.at);
    assert!(heard(&bytes, file) == [before, &vec![0.0; 2 * 4_800], after].concat());
}

/// The last page says when it ends, but not how much of it is only padding. With a gap before it nobody can tell one from the other:
/// the padding is heard, and the silence is shorter by as much.
#[test]
fn a_gap_before_the_last_page_hides_its_padding() {
    for (file, delay, packet, tenth) in [
        ("opus-a.opus", 312, 960, 4_800),
        ("opus-long.opus", 312, 960, 4_800),
        ("vorbis-a.ogg", 0, 1_024, 4_410),
        ("vorbis-long.ogg", 0, 1_024, 4_410),
        // It has none.
        ("ogg-flac-a.oga", 0, 1, 4_410),
        ("ogg-flac-long.oga", 0, 1, 4_410),
    ] {
        let mut pages = 0;
        change_pages(fixture(file), |_, _| pages += 1);
        let sound = read_all(&mut *reader(&fixture(file))).unwrap();
        // The shortest that is one, and that looks shorter.
        for frames in [tenth, 50_000] {
            let gap = between_pages(file, pages - 1, delay, frames);
            for (bytes, case) in both(&gap.bytes, &format!("{frames} before the last page of {file}")) {
                assert_eq!(reader(&bytes).info().length, Length::Exact((sound.len() / 2 + frames) as u64), "{case}");
                // What is heard is the same after a seek.
                let heard = heard(&bytes, &case);
                assert_eq!(heard.len(), sound.len() + 2 * frames, "{case}");
                let (before, after) = sound.split_at(2 * gap.at);
                assert!(heard[..before.len()] == *before, "{case}");
                let silence = heard[before.len()..].windows(after.len()).position(|heard| heard == after);
                let padding = frames - silence.unwrap_or_else(|| panic!("{case}: the last page is missing")) / 2;
                assert!(padding < packet, "{case}: {padding} frames");
            }
        }
    }
}

/// Where a file begins is told by three pages. There can be fewer of them, and the last one does not say how much of it is padding.
#[test]
fn a_few_pages_tell_as_much() {
    for file in ["opus-a.opus", "vorbis-a.ogg", "vorbis-long.ogg", "ogg-flac-a.oga"] {
        let sound = read_all(&mut *reader(&fixture(file))).unwrap();
        let tenth = if file.ends_with(".opus") { 4_800 } else { 4_410 };
        for pages in [2, 3, 4] {
            // Less than there is padding, and more.
            for later in [0, 1, 200, 2_500, 100_000] {
                let case = format!("{file} on {pages} pages, from {later}");
                let bytes = retimed(on_pages(pages, file), |_, old| old + later);
                assert_eq!(reader(&bytes).info().length, Length::Exact(sound.len() as u64 / 2), "{case}");
                assert!(heard(&bytes, &case) == sound, "{case}");
                // The first page alone is wrong. Of two nobody could tell which one.
                let bytes = retimed(on_pages(pages, file), |page, old| old + later + if page == 2 { 2_000 } else { 0 });
                if pages > 2 {
                    assert!(heard(&bytes, &case) == sound, "{case}, with a wrong one");
                }
                let gap = |page| if page == pages + 1 { tenth } else { 0 };
                let bytes = retimed(on_pages(pages, file), |page, old| old + later + gap(page));
                let heard = heard(&bytes, &format!("{case}, with a gap"));
                assert_eq!(heard.len() as u64, sound.len() as u64 + 2 * tenth, "{case}, with a gap");
            }
        }
    }
    // How much of the last page is padding is only known when that is done: here it would also go on from the wrong first page.
    let bytes = retimed(on_pages(3, "vorbis-a.ogg"), |page, old| old + [500, 31, 0][page - 2]);
    let sound = |bytes: &[u8]| read_all(&mut *reader(bytes)).unwrap();
    assert!(sound(&bytes) == sound(&fixture("vorbis-a.ogg")));
}

/// Nobody but who listens can tell whether a recording was interrupted for so long, or whether its times are wrong.
#[test]
fn however_long_a_gap_is_it_is_one() {
    const DAY: usize = 24 * 3_600 * 44_100;
    for (gap, more) in [
        (after_a_packet("alac-a.m4a", 3, 4_096, 0, DAY as u32 / 24 * 20), 0),
        (between_pages("ogg-flac-a.oga", 4, 0, DAY), 0),
        (between_pages("vorbis-a.ogg", 5, 0, DAY), 0),
        (between_pages("opus-a.opus", 5, 312, 30 * DAY), 0),
        // Before the last page, by which it cannot be told how much of it is padding.
        (between_pages("ogg-flac-a.oga", 5, 0, DAY), 0),
        (between_pages("vorbis-a.ogg", 7, 0, DAY), 1_024),
        (between_pages("opus-a.opus", 8, 312, 30 * DAY), 960),
    ] {
        let case = format!("{} with {} frames of nothing", gap.file, gap.frames);
        let sound = read_all(&mut *reader(&fixture(gap.file))).unwrap();
        let mut reader = reader(&gap.bytes);
        let (frames, until) = (sound.len() / 2, gap.at + gap.frames);
        assert_eq!(reader.info().length, Length::Exact((frames + gap.frames) as u64), "{case}");
        for way in [Way::Seek, Way::Near, Way::Back] {
            // Right before it, somewhere in it, and behind it.
            go(&mut *reader, way, gap.at - 100);
            let mut block = PcmBlock::default();
            let mut heard = Vec::new();
            while heard.len() < 2 * 10_000 && reader.read(&mut block).unwrap() {
                heard.extend_from_slice(&block.samples);
            }
            assert!(largest_difference(&heard[..200], &sound[2 * (gap.at - 100)..]) < 1e-5, "{case}");
            assert!(heard[200..].iter().all(|sample| *sample == 0.0), "{case}");
            go(&mut *reader, way, gap.at + gap.frames / 2);
            assert!(reader.read(&mut block).unwrap() && block.samples.iter().all(|sample| *sample == 0.0), "{case}");
            go(&mut *reader, way, until);
            let rest = read_all(&mut *reader).unwrap();
            assert_eq!(rest.len() / 2, frames - gap.at, "{case}");
            if more == 0 {
                assert!(largest_difference(&rest, &sound[2 * gap.at..]) < 1e-5, "{case}");
            }
        }
    }
}

/// Where timestamps are rather wrong than right, what there is follows each other.
#[test]
fn not_every_timestamp_is_believed() {
    let sound = |file: &str| read_all(&mut *reader(&fixture(file))).unwrap();
    // Less than a tenth of a second, which also a rough timestamp can be off by.
    let gap = after_a_packet("alac-a.m4a", 3, 4_096, 0, 4_400);
    assert!(read_all(&mut *reader(&gap.bytes)).unwrap() == sound(gap.file), "a little less than a gap");
    // A time behind the end.
    let mut bytes = in_a_cluster(9, 1_200).bytes;
    let at = find(&bytes, &[0x44, 0x89, 0x88])[0] + 3;
    bytes[at..][..8].copy_from_slice(&104_f64.to_be_bytes());
    assert!(read_all(&mut *reader(&bytes)).unwrap() == sound("mka-s16.mka"), "behind the end");
    // Or of a single page, which says when it ends, and with that when the next one begins. The first one also seems to say where the
    // media does.
    for file in
        ["ogg-flac-long.oga", "opus-long.opus", "vorbis-long.ogg", "ogg-flac-a.oga", "opus-a.opus", "vorbis-a.ogg"]
    {
        let (expected, length) = (sound(file), reader(&fixture(file)).info().length);
        let mut pages = 0;
        change_pages(fixture(file), |_, _| pages += 1);
        let others = [(3, 10_000), (3, 100_000), (3, -9_000), (3, 100_000_000), (4, 7_000), (4, -700)];
        let first = [-i64::MAX, -700, 1_000, 10_000, 200_000_000, 1 << 61].map(|frames| (2, frames));
        let before_last = [-9_000, 7_000, 300_000].map(|frames| (pages - 2, frames));
        for (page, frames) in first.into_iter().chain(others).chain(before_last) {
            let bytes = change_pages(fixture(file), |number, bytes| {
                if number == page {
                    let time: &mut [u8; 8] = (&mut bytes[6..14]).try_into().unwrap();
                    // Less than zero would mean that there is no time at all.
                    *time = i64::from_le_bytes(*time).saturating_add(frames).max(0).to_le_bytes();
                }
            });
            for (bytes, case) in both(&bytes, &format!("page {page} of {file} says {frames} frames more")) {
                assert_eq!(reader(&bytes).info().length, length, "{case}");
                // A seek only knows the first one of them from before.
                let heard = if page == 2 { heard(&bytes, &case) } else { read_all(&mut *reader(&bytes)).unwrap() };
                assert_eq!(heard.len(), expected.len(), "{case}");
                assert!(heard == expected, "{case}");
            }
        }
    }
    // Two pages in a row, and that is behind the end.
    let bytes = change_pages(fixture("ogg-flac-a.oga"), |number, bytes| {
        if number == 3 || number == 4 {
            let time: &mut [u8; 8] = (&mut bytes[6..14]).try_into().unwrap();
            *time = (u64::from_le_bytes(*time) + 200_000).to_le_bytes();
        }
    });
    assert!(read_all(&mut *reader(&bytes)).unwrap() == sound("ogg-flac-a.oga"), "two pages behind the end");
    // A single one that is wrong.
    let mut bytes = fixture("mka-s16.mka");
    lengthen_matroska(&mut bytes, 5_000);
    let at = find(&bytes, &[0xa3, 0x44, 0x04, 0x81])[9];
    add(&mut bytes[at + 4..][..2], 2_000);
    assert!(read_all(&mut *reader(&bytes)).unwrap() == sound("mka-s16.mka"), "a single one");
}

#[test]
fn where_there_is_nothing_it_is_silent() {
    let pages = || all().into_iter().filter(|gap| gap.bytes.starts_with(b"OggS"));
    let straddled = pages().map(|gap| Gap { bytes: straddle(&gap.bytes), ..gap });
    // Between the few pages of the others FFmpeg would take the pictures for the sound.
    let long = pages().filter(|gap| gap.file.contains("long"));
    let beside = long.map(|gap| Gap { bytes: beside_pictures(&straddle(&gap.bytes)), ..gap });
    for gap in all().into_iter().chain(straddled).chain(beside) {
        let case = format!("{} with {} frames of nothing", gap.file, gap.frames);
        let sound = read_all(&mut *reader(&fixture(gap.file))).unwrap();
        let mut reader = reader(&gap.bytes);
        let heard = read_all(&mut *reader).unwrap();
        let frames = (heard.len() - sound.len()) / 2;
        assert!(frames.abs_diff(gap.frames) <= gap.tolerance, "{case}: {frames}");
        let silence = vec![0.0; 2 * frames];
        let expected = [&sound[..2 * gap.at], &silence, &sound[2 * gap.at..]].concat();
        let worst = largest_difference(&heard, &expected);
        assert!(worst == 0.0, "{case}: off by {worst}");
        let end = heard.len() / 2;
        match reader.info().length {
            Length::Exact(length) => assert_eq!(length as usize, end, "{case}"),
            Length::Estimated(length) => assert!(end.abs_diff(length as usize) < 4_096, "{case}: {length} and {end}"),
            Length::Unknown => panic!("{case}"),
        }

        let (begin, after) = (gap.at, gap.at + frames);
        let around = [begin.max(1) - 1, begin, begin + 1, begin + frames / 2, after - 1, after, after + 1, after + 700];
        for target in around.into_iter().chain((0..8).map(|part| end * part / 8 + part)).chain([end - 1]) {
            for way in [Way::Seek, Way::Near, Way::Back] {
                go(&mut *reader, way, target);
                let rest = read_all(&mut *reader).unwrap();
                assert_eq!(rest.len(), heard.len() - 2 * target, "{case}, {way:?} to {target}");
                let worst = largest_difference(&rest, &heard[2 * target..]);
                assert!(worst < 1e-5, "{case}, {way:?} to {target}: off by {worst}");
            }
        }
    }
}

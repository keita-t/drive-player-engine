//! How much a seek has to read.

use drive_player_engine::Seeking;

use crate::input::Input;

/// What a seek in `input`, which was just opened, has to read: that follows from what FFmpeg's demuxers do.
///
/// Most either have a table of all packets by now (MP4, CAF), or packets of one size (PCM). Formats without a container have no
/// table, and FFmpeg says so. Whether their packets are of one size follows from the first ones, one of which has to be read by now.
pub(crate) fn seeking(input: &Input) -> Seeking {
    match input.container().as_str() {
        _ if input.is_matroska() => {
            if input.is_indexed() {
                Seeking::Direct
            } else {
                Seeking::ReadThrough { estimate: None }
            }
        }
        _ if input.is_steady() => Seeking::Direct,
        // A seek table of FLAC makes no difference: FFmpeg uses it only for seeks that do not have to be exact.
        "ogg" | "flac" => Seeking::Search,
        "wav" if !matches!(input.codec().as_str(), "mp2" | "mp3" | "ac3" | "dts") => Seeking::Direct,
        _ if input.has_generic_index() => Seeking::ReadThrough { estimate: input.error() },
        _ => Seeking::Direct,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs, io,
        path::Path,
        slice,
        sync::{Arc, Mutex},
    };

    use drive_player_engine::{AudioReader, ByteSource, Landing, Length, MediaError, MediaOpener, PcmBlock};
    use ffmpeg_sys::*;

    use super::*;
    use crate::{FfmpegOpener, contents::Contents};

    /// Bytes that keep track of which of them are read.
    struct Watched {
        bytes: Vec<u8>,
        /// How many a read gives at most.
        most: usize,
        /// The stretches that were read, one after the other: where each begins and ends.
        read: Mutex<Vec<(u64, u64)>>,
    }

    impl Watched {
        fn new(bytes: &[u8]) -> Arc<Self> {
            Arc::new(Self { bytes: bytes.to_vec(), most: usize::MAX, read: Mutex::default() })
        }

        /// So few at once that hardly more is read than is needed.
        fn closely(bytes: &[u8]) -> Arc<Self> {
            Arc::new(Self { bytes: bytes.to_vec(), most: 64, read: Mutex::default() })
        }
    }

    impl ByteSource for Watched {
        fn open(&self) -> io::Result<u64> {
            Ok(self.bytes.len() as u64)
        }

        fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
            let count = buffer.len().min(self.bytes.len() - position as usize).min(self.most);
            buffer[..count].copy_from_slice(&self.bytes[position as usize..][..count]);
            let (mut read, end) = (self.read.lock().unwrap(), position + count as u64);
            match read.last_mut() {
                Some(last) if last.1 == position => last.1 = end,
                _ => read.push((position, end)),
            }
            Ok(count)
        }
    }

    struct Packet {
        timestamp: i64,
        position: i64,
        bytes: Vec<u8>,
    }

    /// The next packet of `input`.
    fn next(input: &mut Input) -> Option<Packet> {
        // SAFETY: the packet is this function's own, and what it holds is valid until it is freed.
        unsafe {
            let mut packet = av_packet_alloc();
            let next = input.read(packet).unwrap().then(|| Packet {
                // In an Ogg file the last ones have none, but all have a page.
                timestamp: input.page().and_then(|page| input.end_of_page(page)).unwrap_or((*packet).pts),
                position: (*packet).pos,
                bytes: slice::from_raw_parts((*packet).data, (*packet).size as usize).to_vec(),
            });
            av_packet_free(&mut packet);
            next
        }
    }

    fn packets(bytes: &[u8]) -> Vec<Packet> {
        let mut input = Input::open(Watched::new(bytes), bytes.len() as u64).unwrap();
        std::iter::from_fn(|| next(&mut input)).collect()
    }

    /// The media in `bytes`, of which the first packet was read, as it always is before anything else is done.
    fn begun(bytes: &Arc<Watched>) -> Input {
        let mut input = Input::open_as_large(bytes.clone(), bytes.bytes.len() as u64).unwrap();
        next(&mut input).unwrap();
        input.forget_opening();
        input
    }

    /// Whether it can also be estimated where something is, is another matter.
    const READ_THROUGH: Seeking = Seeking::ReadThrough { estimate: None };

    /// What is said about the media in `bytes`, but for that.
    fn stated(bytes: &[u8]) -> Seeking {
        match seeking(&begun(&Watched::new(bytes))) {
            Seeking::ReadThrough { .. } => READ_THROUGH,
            other => other,
        }
    }

    /// What it turns out to take at worst to get to a place in it, if up to `near` of all its bytes are few.
    fn measured(bytes: &[u8], near: f64) -> Seeking {
        let timestamps: Vec<_> = packets(bytes).iter().map(|packet| packet.timestamp).collect();
        let timestamps: Vec<_> = timestamps.into_iter().filter(|timestamp| *timestamp != AV_NOPTS_VALUE).collect();
        let (mut most, mut returns) = (0, usize::MAX);
        for percent in [35, 55, 75, 95] {
            let watched = Watched::closely(bytes);
            let mut input = begun(&watched);
            watched.read.lock().unwrap().clear();
            let target = timestamps[timestamps.len() * percent / 100];
            input.seek(target).unwrap();
            while next(&mut input).is_some_and(|packet| packet.timestamp < target) {}

            let read = watched.read.lock().unwrap();
            // What was just read does not have to be read again, other than here.
            let mut needed = vec![false; bytes.len()];
            read.iter().for_each(|(start, end)| needed[*start as usize..*end as usize].fill(true));
            most = most.max(needed.iter().filter(|needed| **needed).count());
            // A search always goes back again and again, and reading through only once in most cases.
            let far = bytes.len() as u64 / 20;
            returns = returns.min(read.windows(2).filter(|stretches| stretches[1].0 + far < stretches[0].0).count());
        }
        match returns {
            0 | 1 if (most as f64) < near * bytes.len() as f64 => Seeking::Direct,
            0 | 1 => READ_THROUGH,
            _ => Seeking::Search,
        }
    }

    /// Seeks to places all over the media in `bytes`, each time as if nothing but its beginning had been read.
    fn leads_to_the_right_packets(bytes: &[u8]) {
        let all = packets(bytes);
        for target in (0..20).map(|part| &all[all.len() * part / 20]).chain(all.last()) {
            let mut input = begun(&Watched::new(bytes));
            input.seek(target.timestamp).unwrap();
            // FFmpeg does not always tell when the last packet is played. And a place that was borrowed from something else can be
            // behind that.
            let Some(first) = next(&mut input).filter(|first| first.timestamp != AV_NOPTS_VALUE) else { continue };
            let same = all.iter().find(|packet| packet.position == first.position);
            assert_eq!(same.map(|packet| packet.timestamp), Some(first.timestamp), "to {}", target.timestamp);
        }
    }

    fn fixture(file: &str) -> Vec<u8> {
        fs::read(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures")).join(file)).unwrap()
    }

    #[test]
    fn what_is_said_of_a_file_is_what_a_seek_does() {
        let manifest = String::from_utf8(fixture("manifest.txt")).unwrap();
        for file in manifest.lines().filter(|line| !line.starts_with('#')) {
            let file = file.split(' ').next().unwrap();
            let bytes = fixture(file);
            assert_eq!(stated(&bytes), measured(&bytes, 0.9), "{file}");
        }
    }

    /// An element of a Matroska file.
    fn element(id: u32, content: &[u8]) -> Vec<u8> {
        let id: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|byte| *byte == 0).collect();
        [&id[..], &(1 << 28 | content.len() as u32).to_be_bytes(), content].concat()
    }

    const SEEK_HEAD: u32 = 0x114d_9b74;
    const INFO: u32 = 0x1549_a966;
    const TAGS: u32 = 0x1254_c367;
    const CUES: u32 = 0x1c53_bb6b;
    const CLUSTER: u32 = 0x1f43_b675;

    /// A list of elements and where they are.
    fn list(entries: &[(u32, usize)]) -> Vec<u8> {
        let entry = |(id, place): &(u32, usize)| {
            let place = element(0x53ac, &(*place as u32).to_be_bytes());
            // The length of the ID is usually written like this.
            element(0x4dbb, &[&[0x53, 0xab, 0x84], &id.to_be_bytes()[..], &place].concat())
        };
        element(SEEK_HEAD, &entries.iter().map(entry).collect::<Vec<_>>().concat())
    }

    /// A Matroska file of five minutes, in clusters of five seconds.
    struct Matroska {
        /// Which of the clusters the index has.
        indexed: fn(usize) -> bool,
        /// How much later the index says that they are, in milliseconds.
        late: u32,
        /// How much there is before the description of the track, as a picture would be.
        before: usize,
        /// What the list at the beginning says.
        listed: Listed,
        /// Whether there is a video as well, and the index is only one of that.
        is_beside_video: bool,
    }

    enum Listed {
        /// Where the index is.
        Index,
        /// That, and where tags are, of which there are none.
        IndexAndMore,
        /// Where a second list is, which says where the index is.
        List,
        /// Nothing. The index comes before the sound.
        Nothing,
    }

    impl Default for Matroska {
        fn default() -> Self {
            Self { indexed: |_| true, late: 0, before: 0, listed: Listed::Index, is_beside_video: false }
        }
    }

    impl Matroska {
        fn bytes(&self) -> Vec<u8> {
            let sound: Vec<_> = packets(&fixture("bare.ac3")).into_iter().map(|packet| packet.bytes).collect();
            // One frame for every second is enough.
            let cluster = |number: usize| {
                let blocks = (0..5_u16).map(|second| {
                    let [high, low] = (second * 1_000).to_be_bytes();
                    element(
                        0xa3,
                        &[&[0x81, high, low, 0x80], &sound[(number + usize::from(second)) % sound.len()][..]].concat(),
                    )
                });
                let time = element(0xe7, &(number as u32 * 5_000).to_be_bytes());
                let picture = if self.is_beside_video {
                    element(0xa3, &[&[0x82, 0, 0, 0x80], &sound[0][..]].concat())
                } else {
                    vec![]
                };
                element(CLUSTER, &[time, picture, blocks.collect::<Vec<_>>().concat()].concat())
            };
            let clusters: Vec<_> = (0..60).map(cluster).collect();
            // From where the first one is.
            let index = |sound: usize| {
                let point = |number: &usize| {
                    let place = sound + clusters[..*number].iter().map(Vec::len).sum::<usize>();
                    let place = [
                        element(0xf7, &[1 + u8::from(self.is_beside_video)]),
                        element(0xf1, &(place as u32).to_be_bytes()),
                    ]
                    .concat();
                    let time = element(0xb3, &(*number as u32 * 5_000 + self.late).to_be_bytes());
                    element(0xbb, &[time, element(0xb7, &place)].concat())
                };
                let points = (0..clusters.len()).filter(|number| (self.indexed)(*number));
                element(CUES, &points.map(|number| point(&number)).collect::<Vec<_>>().concat())
            };

            let length = element(0x4489, &300_000_f64.to_be_bytes());
            let track = [element(0xd7, &[1]), element(0x83, &[2]), element(0x86, b"A_AC3")].concat();
            let track = [track, element(0xe1, &element(0xb5, &48_000_f64.to_be_bytes()))].concat();
            let size = element(0xe0, &[element(0xb0, &[64]), element(0xba, &[64])].concat());
            let video = [element(0xd7, &[2]), element(0x83, &[1]), element(0x86, b"V_VP8"), size].concat();
            let video = if self.is_beside_video { element(0xae, &video) } else { vec![] };
            let description = [
                element(INFO, &length),
                element(0xec, &vec![0; self.before]),
                element(0x1654_ae6b, &[element(0xae, &track), video].concat()),
            ]
            .concat();
            let sound = clusters.concat();
            // Lists have the same length whatever they say.
            let start = list(&[(CUES, 0), (INFO, 0)]).len() + description.len();
            let end = start + sound.len();
            let (lists, rest) = match self.listed {
                Listed::Index => {
                    (list(&[(CUES, end), (INFO, start - description.len())]), [sound, index(start)].concat())
                }
                Listed::IndexAndMore => (list(&[(CUES, end), (TAGS, 1 << 27)]), [sound, index(start)].concat()),
                Listed::List => {
                    let index = index(start);
                    let entries = [(SEEK_HEAD, end + index.len()), (CLUSTER, 0)];
                    (list(&entries), [sound, index, list(&[(CUES, end)])].concat())
                }
                Listed::Nothing => {
                    let length = index(0).len();
                    (list(&[(CLUSTER, 0), (CLUSTER, 0)]), [index(start + length), sound].concat())
                }
            };
            let header = element(0x1a45_dfa3, &element(0x4282, b"matroska"));
            [header, element(0x1853_8067, &[lists, description, rest].concat())].concat()
        }
    }

    /// What is said about such a file, which also has to be true. That a seek reads about a tenth of it is as intended.
    fn said_of(matroska: Matroska) -> Seeking {
        let bytes = matroska.bytes();
        let stated = stated(&bytes);
        assert_eq!(stated, measured(&bytes, 0.13));
        stated
    }

    #[test]
    fn an_index_helps_if_it_has_places_all_over_the_file() {
        for (indexed, expected) in [
            ((|_| true) as fn(usize) -> bool, Seeking::Direct),
            // Every half minute, and every minute.
            (|cluster| cluster % 6 == 0, Seeking::Direct),
            (|cluster| cluster % 12 == 0, READ_THROUGH),
            (|cluster| cluster < 30, READ_THROUGH),
            (|cluster| cluster < 2, READ_THROUGH),
            (|cluster| cluster == 0 || cluster == 59, READ_THROUGH),
            (|cluster| cluster == 0, READ_THROUGH),
            (|_| false, READ_THROUGH),
        ] {
            assert_eq!(said_of(Matroska { indexed, ..Matroska::default() }), expected);
        }
    }

    #[test]
    fn an_index_is_found_where_it_usually_is() {
        // Listed nowhere, it comes before the sound.
        assert_eq!(said_of(Matroska { listed: Listed::Nothing, ..Matroska::default() }), Seeking::Direct);
        // However much else there is at the beginning.
        assert_eq!(said_of(Matroska { before: 200_000, ..Matroska::default() }), Seeking::Direct);
        // A second list is there for clusters alone. An index in that is not expected, and only found by a seek.
        let bytes = Matroska { listed: Listed::List, ..Matroska::default() }.bytes();
        assert_eq!((stated(&bytes), measured(&bytes, 0.13)), (READ_THROUGH, Seeking::Direct));
    }

    #[test]
    fn an_index_that_ffmpeg_does_not_trust_is_none() {
        // With times of more than a day.
        assert_eq!(said_of(Matroska { late: 100_000_000, ..Matroska::default() }), READ_THROUGH);
    }

    #[test]
    fn an_index_is_used_though_something_else_is_missing() {
        assert_eq!(said_of(Matroska { listed: Listed::IndexAndMore, ..Matroska::default() }), Seeking::Direct);
    }

    /// Whether no byte is in two of these stretches.
    fn is_read_once(read: &[(u64, u64)]) -> bool {
        let is_apart =
            |(at, one): (usize, &(u64, u64))| read[..at].iter().all(|other| one.0 >= other.1 || one.1 <= other.0);
        read.iter().enumerate().all(is_apart)
    }

    #[test]
    fn nothing_is_read_twice_for_the_index() {
        let bytes = Matroska::default().bytes();
        let index = bytes.windows(4).rposition(|id| id == CUES.to_be_bytes()).unwrap() as u64;
        let watched = Watched::new(&bytes);
        let mut input = Input::open(watched.clone(), bytes.len() as u64).unwrap();
        // From the beginning to some place in the sound, in between which it turned to the index.
        let read = std::mem::take(&mut *watched.read.lock().unwrap());
        assert!(read.contains(&(index, bytes.len() as u64)), "{read:?}");
        assert!(is_read_once(&read));
        // Nor is it when that is needed.
        input.seek(200_000).unwrap();
        next(&mut input).unwrap();
        assert!(watched.read.lock().unwrap().iter().all(|(_, end)| *end <= index));
    }

    /// FFmpeg forgets every other place again and again while a long file is played, and those of the index among them.
    #[test]
    fn an_index_helps_as_much_after_much_was_read() {
        for matroska in [Matroska::default(), Matroska { is_beside_video: true, ..Matroska::default() }] {
            let bytes = matroska.bytes();
            let all = packets(&bytes);
            // What it takes to get to a packet after so many were read.
            let seek = |to: usize, most: usize, read: usize| {
                let watched = Watched::closely(&bytes);
                let mut input = begun(&watched);
                input.keep_few_places(most);
                (0..read).for_each(|_| drop(next(&mut input).unwrap()));
                watched.read.lock().unwrap().clear();
                input.seek(all[to].timestamp).unwrap();
                while next(&mut input).unwrap().position != all[to].position {}
                assert_eq!(seeking(&input), Seeking::Direct);
                watched.read.lock().unwrap().iter().map(|(start, end)| end - start).sum::<u64>()
            };
            for to in [20, 147, 203, 288, 290] {
                let at_first = seek(to, 1_000, 0);
                for (most, read) in (62..68).flat_map(|most| [150, 250].map(|read| (most, read))) {
                    let later = seek(to, most, read);
                    assert!(later <= at_first + 64, "{most} places, {read} read, to {to}: {later} and not {at_first}");
                }
            }
        }
    }

    /// To go to the beginning a Matroska file is opened anew. What was learned about it until then still holds.
    #[test]
    fn what_was_found_is_kept_at_the_beginning() {
        // An index that FFmpeg finds only when it looks for one, and none at all, where everything was read.
        for (matroska, read) in [
            (Matroska { listed: Listed::List, ..Matroska::default() }, 0),
            (Matroska { indexed: |_| false, ..Matroska::default() }, 290),
        ] {
            let bytes = matroska.bytes();
            let all = packets(&bytes);
            let watched = Watched::new(&bytes);
            let mut input = begun(&watched);
            assert_eq!(seeking(&input), READ_THROUGH);
            (0..read).for_each(|_| drop(next(&mut input).unwrap()));
            for target in [200_000, 0] {
                input.seek(target).unwrap();
                assert_eq!(seeking(&input), Seeking::Direct, "after a seek to {target}");
            }
            next(&mut input).unwrap();
            watched.read.lock().unwrap().clear();
            input.seek(all[280].timestamp).unwrap();
            let found = std::iter::from_fn(|| next(&mut input)).find(|packet| packet.timestamp >= all[280].timestamp);
            assert_eq!(found.map(|packet| packet.position), Some(all[280].position));
            let read: u64 = watched.read.lock().unwrap().iter().map(|(start, end)| end - start).sum();
            assert!(read < bytes.len() as u64 / 3, "{read} of {}", bytes.len());
        }
    }

    #[test]
    fn an_index_that_was_cut_off_is_none() {
        let bytes = Matroska::default().bytes();
        let bytes = &bytes[..bytes.len() * 9 / 10];
        assert_eq!((stated(bytes), measured(bytes, 0.13)), (READ_THROUGH, READ_THROUGH));
    }

    /// Writes `new` over every `old` in `bytes`.
    fn replace(bytes: &mut [u8], old: &[u8], new: &[u8]) {
        let places: Vec<_> = (0..bytes.len()).filter(|at| bytes[*at..].starts_with(old)).collect();
        assert!(!places.is_empty());
        for at in places {
            bytes[at..][..new.len()].copy_from_slice(new);
        }
    }

    #[test]
    fn an_index_of_what_is_played_at_the_same_time_helps_as_well() {
        let mut bytes = fixture("mka-two.mka");
        for (from, to) in [(1, 2), (2, 1)] {
            replace(&mut bytes, &[0xf7, 0x81, from, 0xf1], &[0xf7, 0x81, to, 0xf1]);
            assert_eq!((stated(&bytes), measured(&bytes, 0.9)), (Seeking::Direct, Seeking::Direct), "{to}");
            leads_to_the_right_packets(&bytes);
        }
    }

    #[test]
    fn the_index_of_a_video_helps_if_it_has_places_all_over_the_file() {
        let beside = |indexed| Matroska { indexed, is_beside_video: true, ..Matroska::default() };
        assert_eq!(said_of(beside(|_| true)), Seeking::Direct);
        assert_eq!(said_of(beside(|cluster| cluster < 30)), READ_THROUGH);
        let mut bytes = beside(|_| true).bytes();
        leads_to_the_right_packets(&bytes);
        // But not the index of something that is not there.
        replace(&mut bytes, &element(0xf7, &[2]), &element(0xf7, &[3]));
        assert_eq!((stated(&bytes), measured(&bytes, 0.13)), (READ_THROUGH, READ_THROUGH));
    }

    /// What a file without a container begins with, and `count` packets as in it. `bits` is how many there are in a second where the
    /// packets have to be padded for that, as an encoder does it.
    fn bare(file: &str, bits: Option<usize>, count: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
        let bytes = fixture(file);
        let packets = packets(&bytes);
        let ends = |number: usize| number * bits.unwrap_or(0) * 1_152 / (8 * 44_100);
        let packet = |number: usize| {
            let mut packet = packets[number % packets.len()].bytes.clone();
            if bits.is_some() {
                let size = ends(number + 1) - ends(number);
                packet.resize(size, 0);
                packet[2] = packet[2] & !2 | u8::from(size > ends(1)) << 1;
            }
            packet
        };
        (bytes[..packets[0].position as usize].to_vec(), (0..count).map(packet).collect())
    }

    /// The formats without a container, each with the bits that need padding, and a packet of another size.
    fn all_bare() -> Vec<(&'static str, Option<usize>, Vec<u8>)> {
        let smaller = |file, at: usize, change: u8, size: usize| {
            let mut packet = packets(&fixture(file))[0].bytes.clone();
            packet[at] ^= change;
            packet.truncate(size);
            packet
        };
        vec![
            ("bare.mp3", Some(160_000), [&[0xff, 0xfb, 0x90, 0x44][..], &[0; 413]].concat()),
            ("bare.mp2", Some(256_000), smaller("bare.mp2", 2, 0xc0 ^ 0xb0, 731)),
            ("bare.ac3", None, smaller("bare.ac3", 4, 0x14 ^ 0x12, 640)),
            ("bare.eac3", None, smaller("bare.eac3", 3, 0x7f ^ 0x3f, 640)),
            ("bare.amr", None, [&[4][..], &[0; 12]].concat()),
            ("bare.awb", None, [&[4][..], &[0; 17]].concat()),
        ]
    }

    #[test]
    fn where_packets_of_one_size_are_is_calculated() {
        for (file, bits, _) in all_bare() {
            let (head, sound) = bare(file, bits, 2_000);
            let bytes = [head, sound.concat()].concat();
            assert_eq!((stated(&bytes), measured(&bytes, 0.03)), (Seeking::Direct, Seeking::Direct), "{file}");
            leads_to_the_right_packets(&bytes);
            for target in packets(&bytes).iter().step_by(71) {
                let mut input = begun(&Watched::new(&bytes));
                input.seek(target.timestamp).unwrap();
                assert_eq!(next(&mut input).unwrap().position, target.position, "{file}");
            }
        }
    }

    /// What a packet of AC-3 or E-AC-3 ends with, for everything after its first two bytes.
    fn checksum(bytes: &[u8]) -> u16 {
        bytes.iter().fold(0_u16, |sum, byte| {
            let sum = sum ^ u16::from(*byte) << 8;
            (0..8).fold(sum, |sum, _| sum << 1 ^ if sum & 0x8000 == 0 { 0 } else { 0x8005 })
        })
    }

    /// At this rate the sizes of AC-3 alternate, and FFmpeg adds up durations that it has rounded.
    #[test]
    fn a_calculated_place_has_the_right_time_where_ffmpeg_does_not_know_it() {
        let sound = packets(&fixture("bare.ac3"));
        // In units of two bytes.
        let ends = |number: usize| number * 192_000 * 1_536 / (16 * 44_100);
        let packet = |number: usize| {
            let mut packet = sound[number % sound.len()].bytes.clone();
            let size = ends(number + 1) - ends(number);
            packet.resize(2 * size, 0);
            packet[4] = 1 << 6 | 20 | u8::from(size > ends(1));
            let end = packet.len() - 2;
            let sum = checksum(&packet[2..end]);
            packet[end..].copy_from_slice(&sum.to_be_bytes());
            packet
        };
        let bytes = (0..3_000).map(packet).collect::<Vec<_>>().concat();
        assert_eq!((stated(&bytes), measured(&bytes, 0.03)), (Seeking::Direct, Seeking::Direct));
        for number in [500_usize, 1_500, 2_900] {
            let timestamp = (number as f64 * 1_536.0 * 90_000.0 / 44_100.0).round() as i64;
            let mut input = begun(&Watched::new(&bytes));
            input.seek(timestamp).unwrap();
            let found = next(&mut input).unwrap();
            assert_eq!((found.position, found.timestamp), (2 * ends(number) as i64, timestamp));
        }
    }

    #[test]
    fn nothing_is_looked_for_where_there_is_a_table() {
        for file in ["amr.3gp", "mp4-eac3.mp4", "mka-ac3.mka"] {
            let bytes = fixture(file);
            let watched = Watched::closely(&bytes);
            let mut input = Input::open_as_large(watched.clone(), bytes.len() as u64).unwrap();
            watched.read.lock().unwrap().clear();
            let first = next(&mut input).unwrap();
            let read: u64 = watched.read.lock().unwrap().iter().map(|(start, end)| end - start).sum();
            assert!(!input.is_steady() && read < 2 * first.bytes.len() as u64, "{file}: {read}");
        }
    }

    #[test]
    fn packets_of_another_size_are_noticed() {
        for (file, bits, other) in all_bare() {
            let (head, sound) = bare(file, bits, 500);
            for at in [1, 150, 300, 450] {
                // One of them, and nothing else from there on.
                let one = [&head, &sound[..at].concat()[..], &other, &sound[at..].concat()].concat();
                let many = [&head, &sound[..at].concat()[..], &other.repeat(500 - at)].concat();
                for bytes in [one, many] {
                    assert!(packets(&bytes).len() >= 500, "{file}");
                    leads_to_the_right_packets(&bytes);
                    if at == 1 {
                        assert_eq!(stated(&bytes), READ_THROUGH, "{file}");
                    }
                }
            }
        }
    }

    #[test]
    fn packets_of_another_size_are_noticed_though_they_add_up() {
        let other = all_bare().into_iter().find(|(file, ..)| *file == "bare.ac3").unwrap().2;
        let (_, sound) = bare("bare.ac3", None, 2_000);
        // Six of them are as large as five others. So all that follow are where they would be without them, but are others.
        assert_eq!(6 * other.len(), 5 * sound[0].len());
        let bytes = [sound[..800].concat(), other.repeat(480), sound[1_200..].concat()].concat();
        assert_eq!(packets(&bytes).len(), 2_080);
        leads_to_the_right_packets(&bytes);
    }

    /// As [`counted`], at 48 kHz, where packets do not need padding.
    fn counted_at_48_khz(sound: &[Vec<u8>]) -> Vec<u8> {
        let mut head = packet_at_48_khz(0xa4, 480);
        head[21..25].copy_from_slice(b"Info");
        head[28] = 3;
        head[29..33].copy_from_slice(&(sound.len() as u32).to_be_bytes());
        head[33..37].copy_from_slice(&(480 + sound.concat().len() as u32).to_be_bytes());
        [head, sound.concat()].concat()
    }

    fn packet_at_48_khz(bit_rate: u8, size: usize) -> Vec<u8> {
        [&[0xff, 0xfb, bit_rate, 0xc4][..], &vec![0; size - 4]].concat()
    }

    /// Sixty smaller packets and as many larger ones that make up for them, far apart: how many there are and how large all are
    /// together is the same as if there were none.
    fn balanced() -> Vec<Vec<u8>> {
        let [plain, small, large] =
            [(0xa4, 480), (0x94, 384), (0xb4, 576)].map(|(rate, size)| packet_at_48_khz(rate, size));
        [vec![plain.clone(); 600], vec![small; 60], vec![plain.clone(); 900], vec![large; 60], vec![plain; 380]]
            .concat()
    }

    #[test]
    fn a_media_that_says_its_packets_differ_is_believed() {
        let bytes = counted_at_48_khz(&balanced());
        let mut tagged = bytes.clone();
        tagged[21..25].copy_from_slice(b"Xing");
        // The other kind has its name further on, and the numbers of bytes and packets after a few others.
        let mut other = bytes.clone();
        let size = (bytes.len() as u32).to_be_bytes();
        other[21..60].fill(0);
        other[36..50].copy_from_slice(&[b"VBRI", &[0, 1, 0, 0, 0, 0][..], &size].concat());
        other[50..54].copy_from_slice(&2_000_u32.to_be_bytes());
        for bytes in [tagged, other] {
            assert_eq!(stated(&bytes), READ_THROUGH);
            leads_to_the_right_packets(&bytes);
        }
        // One that says they are all of one size, and is wrong, is believed as well, if their number and the size of all are right.
        let (all, mut input) = (packets(&bytes), begun(&Watched::new(&bytes)));
        assert_eq!(seeking(&input), Seeking::Direct);
        input.seek(all[1_200].timestamp).unwrap();
        // Sixty packets that are a fifth smaller are as large as 48 others.
        assert_eq!(next(&mut input).unwrap().position, all[1_200 + 12].position);

        // What is only called so is no tag: this is the name of a song.
        let plain = counted_at_48_khz(&vec![packet_at_48_khz(0xa4, 480); 2_000]);
        let name = b"ID3\x03\0\0\0\0\0\x0fTIT2\0\0\0\x05\0\0\0Xing";
        assert_eq!(stated(&[&name[..], &plain].concat()), Seeking::Direct);
        assert_eq!(stated(&[&name[..], &plain[480..]].concat()), Seeking::Direct);
    }

    #[test]
    fn a_stated_number_of_packets_shows_that_others_add_up() {
        let plain = packet_at_48_khz(0xa4, 480);
        // In place of 60 of them, where nobody looks: twice as many that are half as large, or half as many that are twice as large.
        for (other, count) in [(packet_at_48_khz(0x54, 240), 120), (packet_at_48_khz(0xe4, 960), 30)] {
            let sound = [vec![plain.clone(); 1_100], vec![other; count], vec![plain.clone(); 840]].concat();
            leads_to_the_right_packets(&counted_at_48_khz(&sound));
        }
        let bytes = counted_at_48_khz(&vec![plain; 2_000]);
        assert_eq!((stated(&bytes), measured(&bytes, 0.03)), (Seeking::Direct, Seeking::Direct));
        // Nor is something else at the end taken for more of them.
        let bytes = [bytes, vec![0x55; 50_000]].concat();
        assert_eq!((stated(&bytes), measured(&bytes, 0.03)), (Seeking::Direct, Seeking::Direct));
    }

    /// This is what a seek is allowed to get wrong: nothing but reading all of it would tell.
    #[test]
    fn where_nothing_is_stated_others_that_add_up_go_unnoticed_between_the_checks() {
        let plain = packet_at_48_khz(0xa4, 480);
        let sound = [vec![plain.clone(); 1_100], vec![packet_at_48_khz(0x54, 240); 120], vec![plain; 840]].concat();
        let bytes = sound.concat();
        let all = packets(&bytes);
        // Before them nothing is wrong, and after them it is off by as many packets as there are more. It is read to the end.
        for (target, off) in [(900, 0), (1_300, 60), (1_900, 60)] {
            let mut input = begun(&Watched::new(&bytes));
            input.seek(all[target].timestamp).unwrap();
            let found = next(&mut input).unwrap();
            assert_eq!(found.position, all[target + off].position);
            assert_eq!(found.timestamp, all[target].timestamp);
            let rest = std::iter::from_fn(|| next(&mut input)).count();
            assert_eq!(rest, all.len() - target - off - 1);
        }
    }

    #[test]
    fn packets_of_the_same_size_can_be_of_another_length() {
        let (_, mut sound) = bare("bare.eac3", None, 2_000);
        for packet in &mut sound[900..1_100] {
            // Three blocks, and not six.
            packet[4] = packet[4] & !0x30 | 0x20;
            let sum = checksum(&packet[2..766]);
            packet[766..].copy_from_slice(&sum.to_be_bytes());
        }
        let bytes = sound.concat();
        let all = packets(&bytes);
        assert_eq!(all[1_000].timestamp - all[999].timestamp, 1_440);
        leads_to_the_right_packets(&bytes);
    }

    #[test]
    fn something_else_at_the_end_is_not_looked_for_everywhere() {
        let (_, sound) = bare("bare.mp3", Some(160_000), 2_000);
        let size = sound.concat().len();
        let bytes = [sound.concat(), vec![0x55; size / 10]].concat();
        let all = packets(&bytes);
        let (first, last) = (&all[0], &all[1_999]);
        for target in [1_990, 1_999, 2_100, 2_190] {
            let watched = Watched::closely(&bytes);
            let mut input = begun(&watched);
            watched.read.lock().unwrap().clear();
            let timestamp = first.timestamp + (last.timestamp - first.timestamp) / 1_999 * target;
            input.seek(timestamp).unwrap();
            let found = next(&mut input).unwrap();
            let same = all.iter().find(|packet| packet.position == found.position).unwrap();
            assert_eq!(same.timestamp, found.timestamp);
            let read: u64 = watched.read.lock().unwrap().iter().map(|(start, end)| end - start).sum();
            assert!(read < bytes.len() as u64 * 2 / 5, "{read} of {} for packet {target}", bytes.len());
        }
    }

    #[test]
    fn to_a_damaged_part_it_is_read_from_a_place_before_that() {
        let (_, sound) = bare("bare.ac3", None, 2_000);
        let mut bytes = sound.concat();
        bytes[1_190 * 768..1_210 * 768].fill(0);
        let watched = Watched::closely(&bytes);
        let mut input = begun(&watched);
        watched.read.lock().unwrap().clear();
        input.seek(1_200 * 2_880).unwrap();
        // One of the places where it was looked before is in the middle.
        assert!(next(&mut input).unwrap().timestamp >= 1_000 * 2_880);
        let read: u64 = watched.read.lock().unwrap().iter().map(|(start, end)| end - start).sum();
        assert!(read < bytes.len() as u64 / 5, "{read} of {}", bytes.len());
    }

    /// An MP3 file that states that it has so many packets, with those.
    fn counted(stated: u32, sound: &[Vec<u8>]) -> Vec<u8> {
        let mut head = fixture("mp3-cbr-a.mp3")[..542].to_vec();
        let tag = head.windows(4).position(|bytes| bytes == b"Info").unwrap();
        head[tag + 8..][..4].copy_from_slice(&stated.to_be_bytes());
        // FFmpeg does not believe a tag that is wrong about how many bytes there are.
        head[tag + 12..][..4].copy_from_slice(&(522 + sound.concat().len() as u32).to_be_bytes());
        [head, sound.concat()].concat()
    }

    #[test]
    fn a_stated_number_of_packets_is_compared_with_the_size() {
        let (_, sound) = bare("bare.mp3", Some(160_000), 2_000);
        for (count, expected) in [
            (2_000, Seeking::Direct),
            // The one that states it is counted too, of which FFmpeg takes off what is not heard.
            (2_002, Seeking::Direct),
            // Others are smaller, or larger.
            (2_400, READ_THROUGH),
            (1_000, READ_THROUGH),
        ] {
            let bytes = counted(count, &sound);
            assert_eq!((stated(&bytes), measured(&bytes, 0.03)), (expected, expected), "{count}");
            leads_to_the_right_packets(&bytes);
        }
        // It may go on with something else, such as a picture. If it does with more packets, that is seen by the first seek.
        for (rest, expected) in [(vec![0x55; 50_000], Seeking::Direct), (sound[..100].concat(), READ_THROUGH)] {
            let bytes = [counted(2_000, &sound), rest].concat();
            assert_eq!((stated(&bytes), measured(&bytes, 0.06)), (Seeking::Direct, expected));
            leads_to_the_right_packets(&bytes);
        }
    }

    #[test]
    fn hardly_anything_is_read_to_calculate_a_place() {
        let (_, sound) = bare("bare.mp3", Some(160_000), 2_000);
        let far = |bytes: &[u8], targets: &[usize]| {
            let (all, watched) = (packets(bytes), Watched::new(bytes));
            let mut input = Input::open(watched.clone(), bytes.len() as u64).unwrap();
            next(&mut input).unwrap();
            let opened = std::mem::take(&mut *watched.read.lock().unwrap());
            for target in targets {
                input.seek(all[*target].timestamp).unwrap();
                next(&mut input).unwrap();
            }
            let read = watched.read.lock().unwrap();
            (opened, read.iter().filter(|(start, _)| *start > 200_000).count())
        };
        // The first time it is looked whether it is right: three times, or only near the end if that is stated.
        let (stated, unstated) = (counted(2_000, &sound), sound.concat());
        assert_eq!((far(&stated, &[1_200]).1, far(&unstated, &[1_200]).1), (2, 4));
        assert_eq!((far(&stated, &[1_200, 1_700]).1, far(&unstated, &[1_200, 1_700]).1), (3, 5));
        // What is next is read anyway.
        assert_eq!((far(&stated, &[100]).1, far(&unstated, &[100]).1), (0, 0));
        // To open the file, nothing is read twice, or that would not be needed next.
        for bytes in [stated, unstated] {
            let opened = far(&bytes, &[]).0;
            let sound = opened.iter().filter(|(start, _)| start + 200 < bytes.len() as u64).collect::<Vec<_>>();
            assert!(matches!(sound[..], [(0, end)] if *end <= 2 * 64 * 1024), "{opened:?}");
        }
    }

    /// Bytes of which those from some place on do not come.
    struct CutOff(Vec<u8>, u64);

    impl ByteSource for CutOff {
        fn open(&self) -> io::Result<u64> {
            Ok(self.0.len() as u64)
        }

        fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
            let left = self.1.checked_sub(position).filter(|left| *left > 0).ok_or(io::ErrorKind::TimedOut)?;
            let count = buffer.len().min(left as usize);
            buffer[..count].copy_from_slice(&self.0[position as usize..][..count]);
            Ok(count)
        }
    }

    #[test]
    fn a_failure_to_read_is_no_sign_of_another_size() {
        let (_, sound) = bare("bare.ac3", None, 2_000);
        let (bytes, size) = (sound.concat(), 768 * 2_000);
        let timestamp = packets(&bytes)[1_000].timestamp;
        for readable in [size / 5, size * 2 / 5, size * 3 / 5] {
            let mut input = Input::open(Arc::new(CutOff(bytes.clone(), readable)), size).unwrap();
            next(&mut input).unwrap();
            let sought = input.seek(timestamp);
            assert!(matches!(sought, Err(MediaError::Io(_))), "{sought:?} with {readable} bytes");
        }
    }

    /// An MP3 file with packets of any size, and a table of where they are, as encoders make it. `loud` says how large the packet
    /// with a number is, from 0 to 1.
    fn variable(count: usize, loud: impl Fn(usize) -> f64) -> Vec<u8> {
        let bytes = fixture("mp3-vbr-a.mp3");
        let mut sizes = packets(&bytes);
        let mut head = bytes[..sizes[0].position as usize].to_vec();
        sizes.sort_by_key(|packet| packet.bytes.len());
        let sound: Vec<_> =
            (0..count).map(|number| &sizes[((sizes.len() - 1) as f64 * loud(number)) as usize].bytes[..]).collect();

        // They keep up to 400 places, and every other one of those when there are more.
        let (mut ends, mut every, mut end) = (Vec::new(), 1, 0);
        for (number, packet) in sound.iter().enumerate() {
            end += packet.len();
            if (number + 1) % every == 0 {
                ends.push(end);
            }
            if ends.len() == 400 {
                ends = ends.into_iter().skip(1).step_by(2).collect();
                every *= 2;
            }
        }
        let tag = head.windows(4).position(|bytes| bytes == b"Xing").unwrap();
        head[tag + 8..][..4].copy_from_slice(&(count as u32).to_be_bytes());
        head[tag + 12..][..4].copy_from_slice(&(end as u32).to_be_bytes());
        // What the encoder put before and after the sound. The latter is more than a packet, even without the frames that come out late.
        head[tag + 141..][..3].copy_from_slice(&(576_u32 << 12 | 1_720).to_be_bytes()[1..]);
        for entry in 1..100 {
            head[tag + 16 + entry] = (256 * ends[entry * ends.len() / 100] / end) as u8;
        }
        [head, sound.concat()].concat()
    }

    /// Some of these: as loud all the time, louder and louder, mostly silent, and changing quickly.
    fn all_variable() -> Vec<Vec<u8>> {
        let noise = |number: usize| (number * 7_919 % 101) as f64 / 101.0;
        vec![
            variable(3_000, noise),
            variable(5_000, |number| number as f64 / 5_000.0),
            variable(4_000, |number| if (900..1_700).contains(&number) { noise(number) } else { 0.0 }),
            variable(2_500, |number| f64::from(u8::from(number / 200 % 2 == 0))),
        ]
    }

    /// How many packets the time of `found` is from where it should be, and the number of the packet that it is.
    fn astray(all: &[Packet], found: &Packet) -> (i64, usize) {
        let number = all.iter().position(|packet| packet.position == found.position).unwrap();
        let duration = all[1].timestamp - all[0].timestamp;
        assert_eq!((found.timestamp - all[number].timestamp) % duration, 0);
        ((found.timestamp - all[number].timestamp) / duration, number)
    }

    #[test]
    fn an_estimate_is_off_by_no_more_than_it_says() {
        for bytes in all_variable() {
            let all = packets(&bytes);
            let duration = all[1].timestamp - all[0].timestamp;
            let (mut worst, mut error) = (0, 0);
            for target in all.iter().skip(all.len() / 50).step_by(all.len() / 60) {
                let watched = Watched::closely(&bytes);
                let mut input = begun(&watched);
                watched.read.lock().unwrap().clear();
                let Seeking::ReadThrough { estimate: Some(estimate) } = seeking(&input) else { panic!() };
                error = (estimate.as_secs_f64() * 14_112_000.0 / duration as f64).round() as i64;
                assert!(input.seek_near(target.timestamp).unwrap());
                let found = next(&mut input).unwrap();
                assert_eq!(found.timestamp, target.timestamp, "it is said to be the right one");
                worst = worst.max(astray(&all, &found).0.abs());
                // From an entry of the table up to the target, twice, and a little more.
                let read: u64 = watched.read.lock().unwrap().iter().map(|(start, end)| end - start).sum();
                assert!(read < bytes.len() as u64 / 10 + 10_000, "{read} of {}", bytes.len());
            }
            assert!(0 < worst && worst <= error, "{worst} packets, and not {error}");
            assert!(error < all.len() as i64 / 5, "{error} of {}", all.len());
        }
    }

    #[test]
    fn what_an_estimate_led_to_does_not_mix_with_what_is_right() {
        let bytes = &all_variable()[1];
        let all = packets(bytes);
        let mut input = begun(&Watched::new(bytes));
        let go = |input: &mut Input, to: usize, is_near: bool| {
            let timestamp = all[to].timestamp;
            let is_estimated =
                if is_near { input.seek_near(timestamp).unwrap() } else { input.seek(timestamp).is_err() };
            let (off, number) = astray(&all, &next(input).unwrap());
            for _ in 0..100 {
                // All that follow are off by as much.
                assert_eq!(astray(&all, &next(input).unwrap()).0, off);
            }
            (is_estimated, off, number)
        };
        let (is_estimated, off, place) = go(&mut input, 3_000, true);
        assert!(is_estimated && off != 0);
        // The same again, forth and back, as far as it was read and a little further.
        assert_eq!(go(&mut input, 3_040, true), (true, off, place + 40));
        assert_eq!(go(&mut input, 3_010, true), (true, off, place + 10));
        assert_eq!(go(&mut input, 3_160, true), (true, off, place + 160));
        // Somewhere else it is another estimate.
        let (is_estimated, other, _) = go(&mut input, 4_000, true);
        assert!(is_estimated && other != off);
        // None of that counts when it has to be exact.
        for to in [3_010, 500, 4_010, 2_000] {
            assert_eq!(go(&mut input, to, false), (false, 0, to));
        }
        // Now everything up to there is known, and nothing has to be estimated.
        for to in [4_000, 3_000, 4_050] {
            assert_eq!(go(&mut input, to, true), (false, 0, to));
        }
        let (is_estimated, off, place) = go(&mut input, 4_500, true);
        assert!(is_estimated && off != 0);

        // Once it is known how far off it was, that stretch counts as well, for exact seeks too. What comes before it does as ever.
        input.note_error(-off * (all[1].timestamp - all[0].timestamp));
        for (to, is_near) in [(place + 20, true), (place + 90, false), (300, false), (place + 30, false), (4_060, true)]
        {
            assert_eq!(go(&mut input, to, is_near), (false, 0, to));
        }
    }

    #[test]
    fn the_table_is_found_without_reading_anything_for_it() {
        let bytes = variable(3_000, |number| (number % 7) as f64 / 7.0);
        let sound = &bytes[bytes.windows(4).position(|bytes| bytes == b"Xing").unwrap() - 36..];
        // With a picture of any size in front of it.
        for size in [1_000_usize, 64_000, 65_400, 70_000, 300_000] {
            let [a, b, c, d] = [21, 14, 7, 0].map(|shift| (size >> shift & 0x7f) as u8);
            let frame = [&b"APIC"[..], &(size as u32 - 10).to_be_bytes(), &[0, 0], b"\0image/jpeg\0\x03\0"].concat();
            let picture = [&b"ID3\x03\0\0"[..], &[a, b, c, d], &frame, &vec![0x55; size - frame.len()]].concat();
            let bytes = [&picture[..], sound].concat();
            let watched = Watched::new(&bytes);
            let mut input = Input::open(watched.clone(), bytes.len() as u64).unwrap();
            next(&mut input).unwrap();
            assert!(matches!(seeking(&input), Seeking::ReadThrough { estimate: Some(_) }), "{size}");
            let read = watched.read.lock().unwrap();
            // After a very large one FFmpeg itself goes back to the sound.
            assert!(is_read_once(&read) || size == 300_000, "{size}: {read:?}");
        }
    }

    #[test]
    fn what_is_close_is_read_and_not_estimated() {
        let bytes = variable(3_000, |number| (number % 7) as f64 / 7.0);
        let all = packets(&bytes);
        let go = |to: usize| {
            let mut input = Input::open(Watched::new(&bytes), bytes.len() as u64).unwrap();
            next(&mut input).unwrap();
            let is_estimated = input.seek_near(all[to].timestamp).unwrap();
            (is_estimated, next(&mut input).unwrap().position - all[to].position)
        };
        let one_read = all.iter().position(|packet| packet.position > 64 * 1_024).unwrap();
        assert_eq!((go(one_read / 2), go(one_read - 40)), ((false, 0), (false, 0)));
        assert!(go(one_read + 100).0);
    }

    #[test]
    fn the_shortest_of_files_have_an_end_as_well() {
        let bytes = fixture("mp3-vbr-a.mp3");
        let mut input = begun(&Watched::new(&bytes));
        let all = packets(&bytes);
        for packet in &all {
            input.seek(all[0].timestamp).unwrap();
            input.seek_near(packet.timestamp).unwrap();
            while next(&mut input).is_some() {}
        }
        let mut reader = FfmpegOpener.open(Watched::new(&bytes), bytes.len() as u64).unwrap();
        for frame in (0..30_011).step_by(700) {
            assert_eq!(reader.seek_near(frame).unwrap(), Landing { frame, is_estimated: false });
        }
    }

    #[test]
    fn at_the_end_an_estimate_is_put_right() {
        let mut was_off = false;
        for bytes in &all_variable()[1..3] {
            let (all, source) = (packets(bytes), Watched::new(bytes));
            let open = || FfmpegOpener.open(source.clone(), bytes.len() as u64).unwrap();
            let rest = |reader: &mut dyn AudioReader| {
                let (mut samples, mut block) = (Vec::new(), PcmBlock::default());
                while reader.read(&mut block).unwrap() {
                    samples.extend_from_slice(&block.samples);
                }
                samples
            };
            let whole = rest(&mut *open());
            let channels = open().info().speakers.len();
            let Length::Exact(length) = open().info().length else { panic!() };
            assert_eq!(whole.len(), length as usize * channels);
            for target in [length / 2, length * 99 / 100] {
                let mut reader = open();
                let landing = reader.seek_near(target).unwrap();
                assert_eq!(landing, Landing { frame: target, is_estimated: true });
                // It ends as it always does, with nothing added and nothing missing.
                let heard = rest(&mut *reader);
                let real = whole.len() - heard.len();
                assert!(heard == whole[real..], "from frame {target}");
                let off = real as i64 / channels as i64 - target as i64;
                assert_eq!(off % 1_152, 0, "{off}");
                was_off |= off != 0;

                // From then on it is known where that was, and that is read no more.
                source.read.lock().unwrap().clear();
                for near in [true, false] {
                    let again = (target + length) / 2 + off.unsigned_abs();
                    if again < length {
                        let landing = if near {
                            reader.seek_near(again).unwrap()
                        } else {
                            Landing { frame: reader.seek(again).unwrap(), is_estimated: false }
                        };
                        assert_eq!(landing, Landing { frame: again, is_estimated: false });
                        assert!(rest(&mut *reader) == whole[again as usize * channels..], "from frame {again}");
                    }
                }
                let first = all[all.len() * 4 / 10].position as u64;
                assert!(source.read.lock().unwrap().iter().all(|(start, _)| *start > first));

                // What comes before is found as if there had been no estimate, and that again after it.
                let before = length / 4;
                assert_eq!(reader.seek(before).unwrap(), before);
                let (after, expected) = (rest(&mut *reader), &whole[before as usize * channels..]);
                assert_eq!(after.len(), expected.len());
                // The packets were not made to follow each other like this, and the decoder takes long to forget that.
                let worst = after.iter().zip(expected).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(worst < 0.02, "off by {worst} from frame {before}");
            }
        }
        assert!(was_off);
    }

    #[test]
    fn what_was_read_from_an_estimate_is_found_again_by_the_numbers_it_had() {
        let bytes = &all_variable()[1];
        let mut reader = FfmpegOpener.open(Watched::new(bytes), bytes.len() as u64).unwrap();
        let Length::Exact(length) = reader.info().length else { panic!() };
        let channels = reader.info().speakers.len();
        let read = |reader: &mut dyn AudioReader, frames: u64| {
            let (mut samples, mut block) = (Vec::new(), PcmBlock::default());
            while samples.len() < frames as usize * channels && reader.read(&mut block).unwrap() {
                samples.extend_from_slice(&block.samples);
            }
            samples
        };
        // Close to the end, so that all of it is read, and the reader knows by then how far off it was.
        let target = length * 97 / 100;
        assert_eq!(reader.seek_near(target).unwrap(), Landing { frame: target, is_estimated: true });
        let all = read(&mut *reader, length);
        let heard = (all.len() / channels) as u64;
        let end = target + heard;
        assert_ne!(end, length, "it is off");
        for back in [heard - 1, heard / 2, 3_000, 1] {
            assert_eq!(reader.resume(end - back).unwrap(), end - back);
            assert!(
                read(&mut *reader, length) == all[all.len() - back as usize * channels..],
                "{back} frames before the end"
            );
        }
        // There is nothing behind it, by the same numbers.
        assert_eq!(reader.resume(end).unwrap(), end);
        assert!(read(&mut *reader, 1).is_empty());
        // To someone who seeks, the numbers are what they should have been.
        let landing = reader.seek_near(length - 3_000).unwrap();
        assert_eq!(landing, Landing { frame: length - 3_000, is_estimated: false });
        assert!(read(&mut *reader, length) == all[all.len() - 3_000 * channels..]);
        // And from then on they are for everyone.
        assert_eq!(reader.resume(length - 2_000).unwrap(), length - 2_000);
        assert!(read(&mut *reader, length) == all[all.len() - 2_000 * channels..]);

        // That is so for an exact seek as well, if it is the first one after that.
        let mut reader = FfmpegOpener.open(Watched::new(bytes), bytes.len() as u64).unwrap();
        reader.seek_near(target).unwrap();
        let all = read(&mut *reader, length);
        assert_eq!(reader.seek(length - 3_000).unwrap(), length - 3_000);
        assert!(read(&mut *reader, length) == all[all.len() - 3_000 * channels..]);

        // Without an estimate there is no difference.
        reader.seek(length / 10).unwrap();
        let all = read(&mut *reader, 9_000);
        assert_eq!(reader.resume(length / 10 + 4_000).unwrap(), length / 10 + 4_000);
        assert!(read(&mut *reader, 3_000).iter().zip(&all[4_000 * channels..]).all(|(a, b)| a == b));
    }

    /// Of a long media FFmpeg forgets every other place again and again, and one of them may be where an estimate led.
    #[test]
    fn a_stretch_is_still_found_when_its_beginning_was_forgotten() {
        let bytes = &all_variable()[1];
        let all = packets(bytes);
        let duration = all[1].timestamp - all[0].timestamp;
        let target = all[3_000].timestamp;
        // How many places are kept decides which of them are forgotten.
        for (most, read) in (40..72).flat_map(|most| [0, 1, 30, 300].map(|read| (most, read))) {
            let case = format!("{most} places, {read} packets read");
            let watched = Watched::new(bytes);
            let begun = || {
                let mut input = begun(&watched);
                input.keep_few_places(most);
                assert!(input.seek_near(target).unwrap());
                let first = next(&mut input).unwrap();
                assert_eq!(first.timestamp, target, "{case}");
                (0..read).for_each(|_| drop(next(&mut input).unwrap()));
                watched.read.lock().unwrap().clear();
                (input, astray(&all, &first))
            };
            // From an entry of the table, of which there is one for every 50 packets.
            let is_close = |number: usize| {
                let from = watched.read.lock().unwrap().iter().map(|(start, _)| *start).min();
                from.is_none_or(|from| from as i64 >= all[number - 60].position)
            };

            // The decoder needs some packets before the one that is heard, which may be more than there are in the stretch.
            for later in [0, read / 2, read, -200] {
                let (mut input, (off, number)) = begun();
                input.resume(target + later * duration).unwrap();
                let found = next(&mut input).unwrap();
                assert_eq!(astray(&all, &found).0, off, "{case}, going on from {later}");
                assert!(later < 0 || found.timestamp <= target + later * duration, "{case}, going on from {later}");
                assert!(is_close(number), "{case}, going on from {later}");
            }
            for later in [0, read as usize / 2] {
                let (mut input, (off, number)) = begun();
                input.note_error(-off * duration);
                input.seek(all[number + later].timestamp).unwrap();
                let (off, found) = astray(&all, &next(&mut input).unwrap());
                assert!(off == 0 && found <= number + later, "{case}, to {later}: {off}, {found} and not {number}");
                assert!(is_close(number), "{case}, to {later}");
            }
        }
    }

    #[test]
    fn a_table_that_makes_no_sense_is_none() {
        let bytes = variable(1_000, |number| number as f64 / 1_000.0);
        let tag = bytes.windows(4).position(|bytes| bytes == b"Xing").unwrap();
        let estimate = |change: fn(&mut [u8])| {
            let mut bytes = bytes.clone();
            change(&mut bytes[tag..]);
            match seeking(&begun(&Watched::new(&bytes))) {
                Seeking::ReadThrough { estimate } => estimate,
                other => panic!("{other:?}"),
            }
        };
        assert!(estimate(|_| ()).is_some());
        // There is none, or no number of packets or bytes.
        assert_eq!(estimate(|tag| tag[7] &= !4), None);
        assert_eq!(estimate(|tag| tag[7] &= !1), None);
        assert_eq!(estimate(|tag| tag[7] &= !2), None);
        // It goes back, or nowhere.
        assert_eq!(estimate(|tag| tag[16 + 50] = 0), None);
        assert_eq!(estimate(|tag| tag[16..116].fill(0)), None);
        // It is not one.
        assert_eq!(estimate(|tag| tag[..4].fill(0)), None);
        // Some of what it is about was cut off. Then the end does not tell how far off an estimate was.
        let said = |bytes: &[u8]| seeking(&begun(&Watched::new(bytes)));
        assert!(matches!(said(&bytes), Seeking::ReadThrough { estimate: Some(_) }));
        assert_eq!(said(&bytes[..bytes.len() - 500]), READ_THROUGH);
        // Nor does it if something else was put behind it, which FFmpeg sees by the size.
        assert_eq!(said(&[&bytes[..], &bytes[bytes.len() / 5 * 4..]].concat()), READ_THROUGH);
    }

    #[test]
    fn nothing_is_estimated_that_can_be_calculated() {
        let (_, sound) = bare("bare.mp3", Some(160_000), 2_000);
        // There is a table in this one as well.
        let bytes = counted(2_000, &sound);
        let all = packets(&bytes);
        assert!(Contents::find(&bytes[..542], 0).is_some());
        let mut input = begun(&Watched::new(&bytes));
        for to in [1_500, 700] {
            assert!(!input.seek_near(all[to].timestamp).unwrap());
            assert_eq!(next(&mut input).unwrap().position, all[to].position);
        }
    }

    #[test]
    fn where_an_estimate_leads_to_nothing_it_is_sought_exactly() {
        let mut bytes = variable(1_000, |number| (number % 7) as f64 / 7.0);
        let all = packets(&bytes);
        // No packets for a while.
        let (from, to) = (all[500].position as usize, all[560].position as usize);
        bytes[from..to].fill(0);
        let left = packets(&bytes);
        let mut input = begun(&Watched::new(&bytes));
        let target = &left[530];
        assert!(!input.seek_near(target.timestamp).unwrap());
        assert_eq!(next(&mut input).unwrap().position, target.position);
    }

    #[test]
    fn what_a_seek_shows_is_told_from_then_on() {
        let seeking_after = |bytes: &[u8], frame: u64| {
            let mut reader = FfmpegOpener.open(Watched::new(bytes), bytes.len() as u64).unwrap();
            let before = reader.info().seeking;
            reader.seek(frame).unwrap();
            (before, reader.info().seeking)
        };
        // The first packets have the same size, and others do not.
        let (_, sound) = bare("bare.ac3", None, 600);
        let other = all_bare().into_iter().find(|(file, ..)| *file == "bare.ac3").unwrap().2;
        let mixed = [sound[..300].concat(), other, sound[300..].concat()].concat();
        assert_eq!(seeking_after(&mixed, 500 * 1_536), (Seeking::Direct, READ_THROUGH));
        assert_eq!(seeking_after(&sound.concat(), 500 * 1_536), (Seeking::Direct, Seeking::Direct));
        // FFmpeg finds an index only when it looks for one.
        let mut input = begun(&Watched::new(&Matroska { listed: Listed::List, ..Matroska::default() }.bytes()));
        assert_eq!(seeking(&input), READ_THROUGH);
        input.seek(200_000).unwrap();
        assert_eq!(seeking(&input), Seeking::Direct);
    }

    /// Whether an Ogg file holds several recordings is seen from what FFmpeg reads in any case, however little comes at once.
    #[test]
    fn nothing_more_is_read_to_recognize_a_chain() {
        let bytes = fixture("ogg-flac-long.oga");
        // What it is without looking for that.
        for (most, expected) in [(1_000, 107_307), (4_096, 110_363), (20_000, 125_307), (usize::MAX, 130_843)] {
            let watched = Arc::new(Watched { bytes: bytes.clone(), most, read: Mutex::default() });
            Input::open(watched.clone(), bytes.len() as u64).unwrap();
            let read: u64 = watched.read.lock().unwrap().iter().map(|(start, end)| end - start).sum();
            assert_eq!(read, expected, "if no more than {most} come at once");
        }
    }

    #[test]
    fn a_seek_table_of_flac_is_not_used() {
        let bytes = fixture("flac-a.flac");
        let packets = packets(&bytes);
        let start = packets[0].position;
        let points = packets.iter().flat_map(|packet| {
            let [frame, place] = [packet.timestamp, packet.position - start].map(i64::to_be_bytes);
            [&frame[..], &place, &4_096_u16.to_be_bytes()].concat()
        });
        let points: Vec<u8> = points.collect();
        // After the first block, which always has 34 bytes.
        let (head, rest) = bytes.split_at(4 + 4 + 34);
        let bytes = [head, &[3], &(points.len() as u32).to_be_bytes()[1..], &points, rest].concat();
        assert_eq!((stated(&bytes), measured(&bytes, 0.9)), (Seeking::Search, Seeking::Search));
    }

    #[test]
    fn wav_is_not_always_of_blocks_of_one_size() {
        for (file, format, rate, byte_rate, expected) in [
            ("bare.mp2", 0x50, 44_100_u32, 32_000, Seeking::Direct),
            ("bare.mp3", 0x55, 44_100, 20_000, Seeking::Direct),
            ("mp3-vbr-a.mp3", 0x55, 44_100, 20_000, READ_THROUGH),
            ("bare.ac3", 0x2000, 48_000, 24_000, Seeking::Direct),
            ("dts.mp4", 0x2001, 48_000, 96_000, READ_THROUGH),
        ] {
            let sound = packets(&fixture(file)).into_iter().map(|packet| packet.bytes).collect::<Vec<_>>().concat();
            let [size, all, rate, byte_rate] =
                [sound.len() as u32, sound.len() as u32 + 36, rate, byte_rate].map(u32::to_le_bytes);
            let [format, channels, block, bits] = [format, 2, 1, 0_u16].map(u16::to_le_bytes);
            let description = [&format[..], &channels, &rate, &byte_rate, &block, &bits].concat();
            let bytes = [b"RIFF", &all[..], b"WAVEfmt ", &[16, 0, 0, 0], &description, b"data", &size, &sound].concat();
            assert_eq!(seeking(&begun(&Watched::new(&bytes))), expected, "{file}");
            assert_eq!(measured(&bytes, 0.9), expected, "{file}");
            leads_to_the_right_packets(&bytes);
        }
    }
}

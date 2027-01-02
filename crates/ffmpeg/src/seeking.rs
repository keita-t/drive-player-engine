//! How much a seek has to read.

use drive_player_engine::Seeking;

use crate::input::Input;

/// How many seconds a cluster of a Matroska file can last: the times in it are numbers of milliseconds of 16 bits. An index that
/// has all clusters has no longer gaps.
const LONGEST_CLUSTER: f64 = 33.0;

/// What a seek in `input`, which was just opened, has to read: that follows from what FFmpeg's demuxers do.
///
/// Most either have a table of all packets by now (MP4, CAF), or packets of one size (PCM). Those of formats without a
/// container have neither, and FFmpeg says so.
pub(crate) fn seeking(input: &Input) -> Seeking {
    match input.container().as_str() {
        _ if input.is_matroska() => {
            if is_indexed(input) {
                Seeking::Direct
            } else {
                Seeking::ReadThrough
            }
        }
        // A seek table of FLAC makes no difference: FFmpeg uses it only for seeks that do not have to be exact.
        "ogg" | "flac" => Seeking::Search,
        "wav" if !matches!(input.codec().as_str(), "mp2" | "mp3" | "ac3" | "dts") => Seeking::Direct,
        _ if input.has_generic_index() => Seeking::ReadThrough,
        _ => Seeking::Direct,
    }
}

/// Whether FFmpeg knows places all over the audio by now, so that there is one close before any other.
fn is_indexed(input: &Input) -> bool {
    let places = input.places();
    let Some(first) = places.first() else { return false };
    let Some(length) = input.seconds(*first) else { return false };
    let end = first + length;
    let next = places[1..].iter().chain([&end]);
    let longest = (length / 2.0).min(LONGEST_CLUSTER);
    places.iter().zip(next).all(|(place, next)| next - place <= longest)
}

#[cfg(test)]
mod tests {
    use std::{
        fs, io,
        path::Path,
        slice,
        sync::{Arc, Mutex},
    };

    use drive_player_engine::ByteSource;
    use ffmpeg_sys::*;

    use super::*;

    /// Bytes that keep track of which of them are read.
    struct Watched {
        bytes: Vec<u8>,
        /// The stretches that were read, one after the other: where each begins and ends.
        read: Mutex<Vec<(u64, u64)>>,
    }

    impl Watched {
        fn new(bytes: &[u8]) -> Arc<Self> {
            Arc::new(Self { bytes: bytes.to_vec(), read: Mutex::default() })
        }
    }

    impl ByteSource for Watched {
        fn open(&self) -> io::Result<u64> {
            Ok(self.bytes.len() as u64)
        }

        fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
            // So few that hardly more is read than is needed.
            let count = buffer.len().min(self.bytes.len() - position as usize).min(64);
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
                timestamp: (*packet).pts,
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

    /// What is said about the media in `bytes`.
    fn stated(bytes: &[u8]) -> Seeking {
        seeking(&Input::open_as_large(Watched::new(bytes), bytes.len() as u64).unwrap())
    }

    /// What it turns out to take at worst to get to a place in it, if up to `near` of all its bytes are few.
    fn measured(bytes: &[u8], near: f64) -> Seeking {
        let timestamps: Vec<_> = packets(bytes).iter().map(|packet| packet.timestamp).collect();
        let timestamps: Vec<_> = timestamps.into_iter().filter(|timestamp| *timestamp != AV_NOPTS_VALUE).collect();
        let (mut most, mut returns) = (0_u64, usize::MAX);
        for percent in [35, 55, 75, 95] {
            let watched = Watched::new(bytes);
            let mut input = Input::open_as_large(watched.clone(), bytes.len() as u64).unwrap();
            watched.read.lock().unwrap().clear();
            let target = timestamps[timestamps.len() * percent / 100];
            input.seek(target).unwrap();
            while next(&mut input).is_some_and(|packet| packet.timestamp < target) {}

            let read = watched.read.lock().unwrap();
            most = most.max(read.iter().map(|(start, end)| end - start).sum());
            // A search always goes back again and again, and reading through only once in most cases.
            let far = bytes.len() as u64 / 20;
            returns = returns.min(read.windows(2).filter(|stretches| stretches[1].0 + far < stretches[0].1).count());
        }
        match returns {
            0 | 1 if (most as f64) < near * bytes.len() as f64 => Seeking::Direct,
            0 | 1 => Seeking::ReadThrough,
            _ => Seeking::Search,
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
            Self { indexed: |_| true, late: 0, before: 0, listed: Listed::Index }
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
                element(CLUSTER, &[time, blocks.collect::<Vec<_>>().concat()].concat())
            };
            let clusters: Vec<_> = (0..60).map(cluster).collect();
            // From where the first one is.
            let index = |sound: usize| {
                let point = |number: &usize| {
                    let place = sound + clusters[..*number].iter().map(Vec::len).sum::<usize>();
                    let place = [element(0xf7, &[1]), element(0xf1, &(place as u32).to_be_bytes())].concat();
                    let time = element(0xb3, &(*number as u32 * 5_000 + self.late).to_be_bytes());
                    element(0xbb, &[time, element(0xb7, &place)].concat())
                };
                let points = (0..clusters.len()).filter(|number| (self.indexed)(*number));
                element(CUES, &points.map(|number| point(&number)).collect::<Vec<_>>().concat())
            };

            let length = element(0x4489, &300_000_f64.to_be_bytes());
            let track = [element(0xd7, &[1]), element(0x83, &[2]), element(0x86, b"A_AC3")].concat();
            let track = [track, element(0xe1, &element(0xb5, &48_000_f64.to_be_bytes()))].concat();
            let description = [
                element(INFO, &length),
                element(0xec, &vec![0; self.before]),
                element(0x1654_ae6b, &element(0xae, &track)),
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
            (|cluster| cluster % 12 == 0, Seeking::ReadThrough),
            (|cluster| cluster < 30, Seeking::ReadThrough),
            (|cluster| cluster < 2, Seeking::ReadThrough),
            (|cluster| cluster == 0 || cluster == 59, Seeking::ReadThrough),
            (|cluster| cluster == 0, Seeking::ReadThrough),
            (|_| false, Seeking::ReadThrough),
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
        assert_eq!((stated(&bytes), measured(&bytes, 0.13)), (Seeking::ReadThrough, Seeking::Direct));
    }

    #[test]
    fn an_index_that_ffmpeg_does_not_trust_is_none() {
        // With times of more than a day.
        assert_eq!(said_of(Matroska { late: 100_000_000, ..Matroska::default() }), Seeking::ReadThrough);
    }

    #[test]
    fn an_index_is_used_though_something_else_is_missing() {
        assert_eq!(said_of(Matroska { listed: Listed::IndexAndMore, ..Matroska::default() }), Seeking::Direct);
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
        assert!(
            read.iter()
                .enumerate()
                .all(|(at, one)| read[..at].iter().all(|other| one.0 >= other.1 || one.1 <= other.0))
        );
        // Nor is it when that is needed.
        input.seek(200_000).unwrap();
        next(&mut input).unwrap();
        assert!(watched.read.lock().unwrap().iter().all(|(_, end)| *end <= index));
    }

    #[test]
    fn an_index_that_was_cut_off_is_none() {
        let bytes = Matroska::default().bytes();
        let bytes = &bytes[..bytes.len() * 9 / 10];
        assert_eq!((stated(bytes), measured(bytes, 0.13)), (Seeking::ReadThrough, Seeking::ReadThrough));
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
    fn an_index_of_something_else_does_not_help() {
        for file in ["mka-two.mka", "mka-late.mka"] {
            let mut bytes = fixture(file);
            assert_eq!(stated(&bytes), Seeking::Direct, "{file}");
            // As next to a video, which is all that is indexed then.
            replace(&mut bytes, &[0xf7, 0x81, 1, 0xf1], &[0xf7, 0x81, 2, 0xf1]);
            assert_eq!((stated(&bytes), measured(&bytes, 0.9)), (Seeking::ReadThrough, Seeking::ReadThrough), "{file}");
        }
    }

    #[test]
    fn it_is_the_index_of_the_track_that_is_played() {
        let mut bytes = fixture("mka-two.mka");
        // Of its two tracks the second one is now played by default. The first has a flag for that in place of one without effect.
        let tracks = &mut bytes[..600];
        replace(tracks, &[0x88, 0x81, 0], &[0x88, 0x81, 1]);
        replace(&mut tracks[..400], &[0x9c, 0x81, 0], &[0x88, 0x81, 0]);
        assert_eq!(Input::open(Watched::new(&bytes), bytes.len() as u64).unwrap().stream().index, 1);
        for (from, to, expected) in [(1, 2, Seeking::Direct), (2, 1, Seeking::ReadThrough)] {
            replace(&mut bytes, &[0xf7, 0x81, from, 0xf1], &[0xf7, 0x81, to, 0xf1]);
            assert_eq!((stated(&bytes), measured(&bytes, 0.9)), (expected, expected));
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
        for (file, format, rate) in [
            ("bare.mp2", 0x50, 44_100_u32),
            ("bare.mp3", 0x55, 44_100),
            ("bare.ac3", 0x2000, 48_000),
            ("dts.mp4", 0x2001, 48_000),
        ] {
            let sound = packets(&fixture(file)).into_iter().map(|packet| packet.bytes).collect::<Vec<_>>().concat();
            let [size, all, rate, byte_rate] =
                [sound.len() as u32, sound.len() as u32 + 36, rate, 20_000].map(u32::to_le_bytes);
            let [format, channels, block, bits] = [format, 2, 1, 0_u16].map(u16::to_le_bytes);
            let description = [&format[..], &channels, &rate, &byte_rate, &block, &bits].concat();
            let bytes = [b"RIFF", &all[..], b"WAVEfmt ", &[16, 0, 0, 0], &description, b"data", &size, &sound].concat();
            assert_eq!((stated(&bytes), measured(&bytes, 0.9)), (Seeking::ReadThrough, Seeking::ReadThrough), "{file}");
        }
    }
}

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
                Seeking::ReadThrough
            }
        }
        _ if input.is_steady() => Seeking::Direct,
        // A seek table of FLAC makes no difference: FFmpeg uses it only for seeks that do not have to be exact.
        "ogg" | "flac" => Seeking::Search,
        "wav" if !matches!(input.codec().as_str(), "mp2" | "mp3" | "ac3" | "dts") => Seeking::Direct,
        _ if input.has_generic_index() => Seeking::ReadThrough,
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

    use drive_player_engine::{ByteSource, MediaError};
    use ffmpeg_sys::*;

    use super::*;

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

    /// The media in `bytes`, of which the first packet was read, as it always is before anything else is done.
    fn begun(bytes: &Arc<Watched>) -> Input {
        let mut input = Input::open_as_large(bytes.clone(), bytes.bytes.len() as u64).unwrap();
        next(&mut input).unwrap();
        input.forget_opening();
        input
    }

    /// What is said about the media in `bytes`.
    fn stated(bytes: &[u8]) -> Seeking {
        seeking(&begun(&Watched::new(bytes)))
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
            0 | 1 => Seeking::ReadThrough,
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
        assert_eq!(said_of(beside(|cluster| cluster < 30)), Seeking::ReadThrough);
        let mut bytes = beside(|_| true).bytes();
        leads_to_the_right_packets(&bytes);
        // But not the index of something that is not there.
        replace(&mut bytes, &element(0xf7, &[2]), &element(0xf7, &[3]));
        assert_eq!((stated(&bytes), measured(&bytes, 0.13)), (Seeking::ReadThrough, Seeking::ReadThrough));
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
                        assert_eq!(stated(&bytes), Seeking::ReadThrough, "{file}");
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
            assert_eq!(stated(&bytes), Seeking::ReadThrough);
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
            (2_400, Seeking::ReadThrough),
            (1_000, Seeking::ReadThrough),
        ] {
            let bytes = counted(count, &sound);
            assert_eq!((stated(&bytes), measured(&bytes, 0.03)), (expected, expected), "{count}");
            leads_to_the_right_packets(&bytes);
        }
        // It may go on with something else, such as a picture. If it does with more packets, that is seen by the first seek.
        for (rest, expected) in [(vec![0x55; 50_000], Seeking::Direct), (sound[..100].concat(), Seeking::ReadThrough)] {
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
            ("mp3-vbr-a.mp3", 0x55, 44_100, 20_000, Seeking::ReadThrough),
            ("bare.ac3", 0x2000, 48_000, 24_000, Seeking::Direct),
            ("dts.mp4", 0x2001, 48_000, 96_000, Seeking::ReadThrough),
        ] {
            let sound = packets(&fixture(file)).into_iter().map(|packet| packet.bytes).collect::<Vec<_>>().concat();
            let [size, all, rate, byte_rate] =
                [sound.len() as u32, sound.len() as u32 + 36, rate, byte_rate].map(u32::to_le_bytes);
            let [format, channels, block, bits] = [format, 2, 1, 0_u16].map(u16::to_le_bytes);
            let description = [&format[..], &channels, &rate, &byte_rate, &block, &bits].concat();
            let bytes = [b"RIFF", &all[..], b"WAVEfmt ", &[16, 0, 0, 0], &description, b"data", &size, &sound].concat();
            assert_eq!((stated(&bytes), measured(&bytes, 0.9)), (expected, expected), "{file}");
            leads_to_the_right_packets(&bytes);
        }
    }
}

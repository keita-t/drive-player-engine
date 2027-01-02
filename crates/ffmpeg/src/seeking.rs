//! How much a seek has to read.

use drive_player_engine::{MediaError, Seeking};

use crate::{
    input::Input,
    matroska::{Head, index_has},
};

/// What a seek in `input`, which was just opened, has to read: that follows from what FFmpeg's demuxers do.
///
/// Most either have a table of all packets by now (MP4, CAF), or packets of one size (PCM). Those of formats without a
/// container have neither, and FFmpeg says so.
pub(crate) fn seeking(input: &mut Input) -> Result<Seeking, MediaError> {
    let head = input.take_head();
    Ok(match input.container().as_str() {
        _ if input.is_matroska() => {
            if has_index(input, &Head::new(&head))? {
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
    })
}

/// Whether FFmpeg will find an index of the audio in a Matroska file.
fn has_index(input: &Input, head: &Head) -> Result<bool, MediaError> {
    let Some(place) = head.index.filter(|place| *place < input.size()) else { return Ok(false) };
    if input.streams().count() == 1 {
        // It cannot be of anything else. So nothing more is read of most files that are only sound.
        return Ok(true);
    }
    // Next to a video, the index usually has only places of that.
    let Some(track) = head.audio_tracks.get(input.audio_index()) else { return Ok(false) };
    Ok(index_has(&input.bytes_at(place)?, *track))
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

    fn open(bytes: &[u8]) -> Input {
        Input::open(Watched::new(bytes), bytes.len() as u64).unwrap()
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
        let mut input = open(bytes);
        std::iter::from_fn(|| next(&mut input)).collect()
    }

    /// What is said about the media in `bytes`.
    fn stated(bytes: &[u8]) -> Seeking {
        seeking(&mut open(bytes)).unwrap()
    }

    /// What a seek to a place far behind turns out to do in it.
    fn measured(bytes: &[u8]) -> Seeking {
        let mut timestamps: Vec<_> = packets(bytes).iter().map(|packet| packet.timestamp).collect();
        timestamps.retain(|timestamp| *timestamp != AV_NOPTS_VALUE);
        let watched = Watched::new(bytes);
        let mut input = Input::open_as_large(watched.clone(), bytes.len() as u64).unwrap();
        watched.read.lock().unwrap().clear();
        input.seek(timestamps[timestamps.len() * 7 / 10]).unwrap();

        let read = watched.read.lock().unwrap();
        let amount: u64 = read.iter().map(|(start, end)| end - start).sum();
        // A search goes back again and again. Reading through does so once at most: from an index that did not help.
        let far = bytes.len() as u64 / 20;
        let returns = read.windows(2).filter(|stretches| stretches[1].0 + far < stretches[0].1).count();
        match returns {
            _ if amount < bytes.len() as u64 / 10 => Seeking::Direct,
            0 | 1 => Seeking::ReadThrough,
            _ => Seeking::Search,
        }
    }

    fn fixture(file: &str) -> Vec<u8> {
        fs::read(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures")).join(file)).unwrap()
    }

    /// Writes `new` over every `old` in `bytes`.
    fn replace(bytes: &mut [u8], old: &[u8], new: &[u8]) {
        let places: Vec<_> = (0..bytes.len()).filter(|at| bytes[*at..].starts_with(old)).collect();
        assert!(!places.is_empty());
        for at in places {
            bytes[at..][..new.len()].copy_from_slice(new);
        }
    }

    /// The names of all files, those of Matroska with how many clusters they have.
    fn files() -> Vec<(String, usize)> {
        let manifest = String::from_utf8(fixture("manifest.txt")).unwrap();
        let files = manifest.lines().filter(|line| !line.starts_with('#')).map(|line| line.split(' ').next().unwrap());
        let clusters = |file| fixture(file).windows(4).filter(|id| *id == [0x1f, 0x43, 0xb6, 0x75]).count();
        files.map(|file| (file.to_owned(), clusters(file))).collect()
    }

    #[test]
    fn what_is_said_of_a_file_is_what_a_seek_does() {
        for (file, clusters) in files() {
            let (bytes, stated) = (fixture(&file), stated(&fixture(&file)));
            // An index leads to the beginning of a cluster, and with only one of them there is nowhere to go.
            let expected = if clusters == 1 { Seeking::Direct } else { measured(&bytes) };
            assert_eq!(stated, expected, "{file}");
        }
    }

    #[test]
    fn matroska_without_an_index_is_read_through() {
        for (file, _) in files().into_iter().filter(|(_, clusters)| *clusters > 2) {
            let mut bytes = fixture(&file);
            assert_eq!(stated(&bytes), Seeking::Direct, "{file}");
            // The index is still there, but the beginning does not tell of it: it has another entry for the description instead.
            replace(
                &mut bytes,
                &[0x53, 0xab, 0x84, 0x1c, 0x53, 0xbb, 0x6b],
                &[0x53, 0xab, 0x84, 0x15, 0x49, 0xa9, 0x66],
            );
            assert_eq!((stated(&bytes), measured(&bytes)), (Seeking::ReadThrough, Seeking::ReadThrough), "{file}");
        }
    }

    #[test]
    fn an_index_of_something_else_does_not_help() {
        for file in ["mka-two.mka", "mka-late.mka"] {
            let mut bytes = fixture(file);
            assert_eq!(stated(&bytes), Seeking::Direct, "{file}");
            // As next to a video, which is all that is indexed then.
            replace(&mut bytes, &[0xf7, 0x81, 1, 0xf1], &[0xf7, 0x81, 2, 0xf1]);
            assert_eq!((stated(&bytes), measured(&bytes)), (Seeking::ReadThrough, Seeking::ReadThrough), "{file}");
        }
    }

    #[test]
    fn it_is_the_index_of_the_track_that_is_played() {
        let mut bytes = fixture("mka-two.mka");
        // Of its two tracks the second one is now played by default. The first has a flag for that in place of one without effect.
        let tracks = &mut bytes[..600];
        replace(tracks, &[0x88, 0x81, 0], &[0x88, 0x81, 1]);
        replace(&mut tracks[..400], &[0x9c, 0x81, 0], &[0x88, 0x81, 0]);
        assert_eq!(open(&bytes).audio_index(), 1);
        for (from, to, expected) in [(1, 2, Seeking::Direct), (2, 1, Seeking::ReadThrough)] {
            replace(&mut bytes, &[0xf7, 0x81, from, 0xf1], &[0xf7, 0x81, to, 0xf1]);
            assert_eq!((stated(&bytes), measured(&bytes)), (expected, expected));
        }
    }

    #[test]
    fn an_index_that_was_cut_off_is_none() {
        let bytes = fixture("mka-ac3.mka");
        let bytes = &bytes[..bytes.len() * 9 / 10];
        assert_eq!((stated(bytes), measured(bytes)), (Seeking::ReadThrough, Seeking::ReadThrough));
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
        assert_eq!((stated(&bytes), measured(&bytes)), (Seeking::Search, Seeking::Search));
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
            assert_eq!((stated(&bytes), measured(&bytes)), (Seeking::ReadThrough, Seeking::ReadThrough), "{file}");
        }
    }
}

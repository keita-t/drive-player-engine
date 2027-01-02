//! What FFmpeg does not tell about a Matroska file before the first seek: whether it has an index that will be used.
//!
//! FFmpeg only looks for the index when it needs it, as that usually lies at the end of the file. But where it is stands at the
//! beginning, among the first bytes, which have been read by then.

use std::{io, iter};

const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114d_9b74;
const SEEK: u32 = 0x4dbb;
const SEEK_ID: u32 = 0x53ab;
const SEEK_POSITION: u32 = 0x53ac;
const INFO: u32 = 0x1549_a966;
const TIMESTAMP_SCALE: u32 = 0x2a_d7b1;
const TRACKS: u32 = 0x1654_ae6b;
const TRACK_ENTRY: u32 = 0xae;
const TRACK_NUMBER: u32 = 0xd7;
const TRACK_TYPE: u32 = 0x83;
const CLUSTER: u32 = 0x1f43_b675;
const CUES: u32 = 0x1c53_bb6b;
const CUE_POINT: u32 = 0xbb;
const CUE_TIME: u32 = 0xb3;
const CUE_TRACK_POSITIONS: u32 = 0xb7;
const CUE_TRACK: u32 = 0xf7;

/// The type of a track that is audio.
const AUDIO: u64 = 2;

/// An element: what it is, and what it holds, as far as that is among the bytes.
struct Element<'a> {
    id: u32,
    /// Where it begins, and where what it holds does.
    start: usize,
    inside: usize,
    content: &'a [u8],
    /// Whether all of it is among the bytes.
    is_whole: bool,
}

impl Element<'_> {
    fn number(&self) -> u64 {
        self.content.iter().fold(0, |number, byte| number << 8 | u64::from(*byte))
    }

    fn children(&self, id: u32) -> impl Iterator<Item = Element<'_>> {
        elements(self.content).filter(move |element| element.id == id)
    }

    fn child(&self, id: u32) -> Option<u64> {
        self.children(id).next().map(|element| element.number())
    }
}

/// The elements that follow each other in `bytes`.
fn elements(bytes: &[u8]) -> impl Iterator<Item = Element<'_>> {
    let mut at = 0;
    iter::from_fn(move || {
        let start = at;
        let (id, length) = variable(bytes.get(at..)?)?;
        at += length;
        let (size, length) = variable(&bytes[at..])?;
        at += length;
        let (inside, left) = (at, &bytes[at..]);
        // Without the bit that marks its length. Where all others are set, the size is not known: it goes on to the end.
        let mark = 1 << (7 * length);
        let size = if size == 2 * mark - 1 { usize::MAX } else { usize::try_from(size - mark).unwrap_or(usize::MAX) };
        at = at.saturating_add(size);
        let content = &left[..size.min(left.len())];
        Some(Element { id: u32::try_from(id).ok()?, start, inside, content, is_whole: size <= left.len() })
    })
}

/// The number that `bytes` begin with, which tells by its first bit that is set how many bytes it has, and that.
fn variable(bytes: &[u8]) -> Option<(u64, usize)> {
    let length = bytes.first()?.leading_zeros() as usize + 1;
    let number = bytes.get(..length).filter(|_| length <= 8)?;
    Some((number.iter().fold(0, |number, byte| number << 8 | u64::from(*byte)), length))
}

/// Whether `bytes` begin with an element and have all of it.
pub(crate) fn is_whole(bytes: &[u8]) -> bool {
    elements(bytes).next().is_some_and(|element| element.is_whole)
}

/// An entry of a [`SEEK_HEAD`]: the ID of an element, and where that is in the file.
type Entry = (u64, u64);

/// What the first bytes of a file tell.
#[derive(Debug, PartialEq, Eq)]
struct Head {
    /// Where the content of the segment begins, from where all places are counted.
    origin: u64,
    listed: Vec<Entry>,
    /// Where the index is, if it comes before the sound. One that only turns up behind the sound, unlisted, is of no use.
    index: Option<u64>,
    /// The numbers of the audio tracks, in order.
    audio_tracks: Vec<u64>,
    /// How many nanoseconds the unit of time has.
    timestamp_scale: u64,
}

impl Head {
    fn new(bytes: &[u8]) -> Self {
        let mut head =
            Self { origin: 0, listed: Vec::new(), index: None, audio_tracks: Vec::new(), timestamp_scale: 1_000_000 };
        let Some(segment) = elements(bytes).find(|element| element.id == SEGMENT) else { return head };
        head.origin = segment.inside as u64;
        for element in elements(segment.content) {
            match element.id {
                SEEK_HEAD => head.listed.extend(entries(&element, head.origin)),
                CUES => head.index = Some(head.origin + element.start as u64),
                INFO => {
                    let scale = element.child(TIMESTAMP_SCALE).filter(|scale| *scale > 0);
                    head.timestamp_scale = scale.unwrap_or(head.timestamp_scale);
                }
                TRACKS => {
                    let is_audio = |track: &Element| track.child(TRACK_TYPE) == Some(AUDIO);
                    let tracks = element.children(TRACK_ENTRY).filter(is_audio);
                    head.audio_tracks = tracks.map(|track| track.child(TRACK_NUMBER).unwrap_or(0)).collect();
                }
                CLUSTER => break,
                _ => {}
            }
        }
        head
    }
}

fn entries(seek_head: &Element, origin: u64) -> Vec<Entry> {
    let entry = |seek: Element| Some((seek.child(SEEK_ID)?, seek.child(SEEK_POSITION)?.saturating_add(origin)));
    seek_head.children(SEEK).filter_map(entry).collect()
}

/// Whether FFmpeg will go by an index to find a place in an audio track, the one that has `audio` others before it.
///
/// `head` is what the file begins with, and `size` how long it is. `read` gives what follows a place in it: an element, or as much
/// of that as is worth reading. It is asked for what is not in `head`, which is the index of most files, and at most one thing more.
pub(crate) fn has_index(
    head: &[u8],
    size: u64,
    audio: usize,
    read: impl Fn(u64) -> io::Result<Vec<u8>>,
) -> io::Result<bool> {
    let element_at = |place: u64| {
        let known = usize::try_from(place).ok().and_then(|place| head.get(place..));
        known.filter(|bytes| is_whole(bytes)).map_or_else(|| read(place), |bytes| Ok(bytes.to_vec()))
    };
    let Head { origin, mut listed, index, audio_tracks, timestamp_scale } = Head::new(head);
    let Some(track) = audio_tracks.get(audio) else { return Ok(false) };
    let find = |listed: &[Entry], id: u32| listed.iter().find(|entry| entry.0 == id.into()).map(|entry| entry.1);
    let index = match index {
        Some(place) => place,
        None => {
            // There can be a second list, which the first one leads to.
            if let (None, Some(place)) = (find(&listed, CUES), find(&listed, SEEK_HEAD)) {
                let bytes = element_at(place)?;
                let second = elements(&bytes).next().filter(|element| element.id == SEEK_HEAD);
                listed.extend(second.iter().flat_map(|second| entries(second, origin)));
            }
            // FFmpeg looks at everything that is listed but the clusters, and trusts no index if something is not there.
            let is_missing = |entry: &Entry| entry.0 != CLUSTER.into() && entry.1 >= size;
            match find(&listed, CUES) {
                Some(place) if !listed.iter().any(is_missing) => place,
                _ => return Ok(false),
            }
        }
    };
    Ok(is_used(&element_at(index)?, *track, timestamp_scale))
}

/// Whether the index that `bytes` begin with is one that FFmpeg uses for a track.
fn is_used(bytes: &[u8], track: u64, timestamp_scale: u64) -> bool {
    let Some(index) = elements(bytes).next().filter(|element| element.id == CUES) else { return false };
    // Where the second point is more than a day after the beginning, FFmpeg takes the whole index for broken.
    let second = index.children(CUE_POINT).nth(1).and_then(|point| point.child(CUE_TIME));
    if second.is_some_and(|time| time as f64 > 1e14 / timestamp_scale as f64) {
        return false;
    }
    // From the last place on FFmpeg reads everything. So one alone is no help. It is all there is in a file of one cluster.
    let is_of_track = |point: &Element| {
        point.children(CUE_TRACK_POSITIONS).any(|positions| positions.child(CUE_TRACK) == Some(track))
    };
    index.children(CUE_POINT).filter(is_of_track).nth(1).is_some()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn element(id: u32, content: &[u8]) -> Vec<u8> {
        let id: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|byte| *byte == 0).collect();
        [&id[..], &(1 << 28 | content.len() as u32).to_be_bytes(), content].concat()
    }

    fn track(number: u8, kind: u8) -> Vec<u8> {
        element(TRACK_ENTRY, &[element(TRACK_NUMBER, &[number]), element(TRACK_TYPE, &[kind])].concat())
    }

    /// A file without a size, as one that is written while it is sent.
    fn file(content: &[Vec<u8>]) -> Vec<u8> {
        [&element(0x1a45_dfa3, &[1, 2, 3])[..], &SEGMENT.to_be_bytes(), &[0xff], &content.concat()].concat()
    }

    /// Where the element behind `content` begins: first in the file, then as the file states it.
    fn behind(content: &[Vec<u8>]) -> (u64, [u8; 2]) {
        (file(content).len() as u64, (content.concat().len() as u16).to_be_bytes())
    }

    fn seek_head(entries: &[(u32, [u8; 2])]) -> Vec<u8> {
        let entry = |(id, place): &(u32, [u8; 2])| {
            element(SEEK, &[element(SEEK_ID, &id.to_be_bytes()), element(SEEK_POSITION, place)].concat())
        };
        element(SEEK_HEAD, &entries.iter().map(entry).collect::<Vec<_>>().concat())
    }

    /// An index with a point for each track and time.
    fn index(points: &[(u8, u32)]) -> Vec<u8> {
        let point = |(track, time): &(u8, u32)| {
            let positions = element(CUE_TRACK_POSITIONS, &element(CUE_TRACK, &[*track]));
            element(CUE_POINT, &[element(CUE_TIME, &time.to_be_bytes()), positions].concat())
        };
        element(CUES, &points.iter().map(point).collect::<Vec<_>>().concat())
    }

    /// Two audio tracks, 4 and 9, among others.
    fn tracks() -> Vec<u8> {
        element(TRACKS, &[track(1, 1), track(4, 2), track(7, 17), track(9, 2)].concat())
    }

    fn cluster() -> Vec<u8> {
        element(CLUSTER, &[0; 20])
    }

    /// Whether there is an index for an audio track of `bytes`, of which the first `known` were read, and where that looks.
    fn looked_for(bytes: &[u8], known: usize, audio: usize) -> (bool, Vec<u64>) {
        let places = RefCell::new(Vec::new());
        let read = |place: u64| {
            places.borrow_mut().push(place);
            Ok(bytes.get(place as usize..).unwrap_or_default().to_vec())
        };
        let found = has_index(&bytes[..known], bytes.len() as u64, audio, read).unwrap();
        (found, places.into_inner())
    }

    const TWO_POINTS: [(u8, u32); 2] = [(4, 0), (4, 500)];

    #[test]
    fn an_index_is_looked_for_where_the_beginning_says() {
        // The list has the same length whatever is in it.
        let content = |place| vec![seek_head(&[(TRACKS, [0, 50]), (CUES, place)]), tracks(), cluster()];
        let (place, stated) = behind(&content([0, 0]));
        let bytes = [&file(&content(stated))[..], &index(&TWO_POINTS)].concat();
        assert_eq!(looked_for(&bytes, place as usize, 0), (true, vec![place]));
        // The other track has no places in it.
        assert_eq!(looked_for(&bytes, place as usize, 1), (false, vec![place]));
        assert_eq!(looked_for(&bytes, place as usize, 2), (false, vec![]));
        // What was read already is not read again, unless it ends too early.
        assert_eq!(looked_for(&bytes, bytes.len(), 0), (true, vec![]));
        assert_eq!(looked_for(&bytes, bytes.len() - 1, 0), (true, vec![place]));
    }

    #[test]
    fn an_index_counts_without_being_listed_if_it_comes_before_the_sound() {
        let (void, index) = (element(0xec, &[0; 9]), index(&TWO_POINTS));
        let bytes = file(&[void.clone(), index.clone(), tracks(), cluster()]);
        assert_eq!(looked_for(&bytes, bytes.len(), 0), (true, vec![]));
        let bytes = file(&[void, tracks(), cluster(), index]);
        assert_eq!(looked_for(&bytes, bytes.len(), 0), (false, vec![]));
    }

    #[test]
    fn a_second_list_is_read_if_the_first_has_no_index() {
        let content = |place| vec![seek_head(&[(SEEK_HEAD, place)]), tracks(), cluster(), index(&TWO_POINTS)];
        let (list, stated) = behind(&content([0, 0]));
        let (index, index_stated) = behind(&content([0, 0])[..3]);
        let begin = file(&content(stated));
        let bytes = [&begin[..], &seek_head(&[(CUES, index_stated)])].concat();
        assert_eq!(looked_for(&bytes, index as usize, 0), (true, vec![list, index]));
        // Which is not needed if both are in the first.
        let content = |index: [u8; 2]| {
            vec![seek_head(&[(SEEK_HEAD, [index[0], index[1] + 1]), (CUES, index)]), tracks(), cluster()]
        };
        let (place, stated) = behind(&content([0, 0]));
        let both = [&file(&content(stated))[..], &self::index(&TWO_POINTS)].concat();
        assert_eq!(looked_for(&both, place as usize, 0), (true, vec![place]));
        // It can be one of the clusters alone, and may even lead back to itself.
        for entry in [(CLUSTER, [0, 9]), (SEEK_HEAD, stated)] {
            let bytes = [&begin[..], &seek_head(&[entry])].concat();
            assert_eq!(looked_for(&bytes, index as usize, 0), (false, vec![list]));
        }
    }

    #[test]
    fn an_index_is_not_trusted_if_something_else_is_missing() {
        for (id, place, expected) in
            [(TRACKS, [0, 50], true), (INFO, [0xff, 0xff], false), (CLUSTER, [0xff, 0xff], true)]
        {
            let content = |index| vec![seek_head(&[(CUES, index), (id, place)]), tracks(), cluster()];
            let bytes = [&file(&content(behind(&content([0, 0])).1))[..], &index(&TWO_POINTS)].concat();
            assert_eq!(looked_for(&bytes, bytes.len(), 0).0, expected);
        }
    }

    #[test]
    fn an_index_needs_two_places_of_the_track() {
        let uses = |points: &[(u8, u32)], track| is_used(&index(points), track, 1_000_000);
        let points = [(1, 0), (1, 5), (3, 5), (1, 9)];
        assert_eq!([1, 2, 3].map(|track| uses(&points, track)), [true, false, false]);
        assert!(!uses(&points[..1], 1));
        // Only the beginning of it was read.
        let bytes = index(&points);
        assert!(is_used(&bytes[..bytes.len() - 1], 1, 1_000_000));
        assert!(!is_used(&cluster(), 1, 1_000_000));
    }

    #[test]
    fn an_index_with_an_absurd_time_is_not_used() {
        let uses = |time, scale| is_used(&index(&[(1, 0), (1, time), (1, 7)]), 1, scale);
        assert!(uses(100_000_000, 1_000_000));
        assert!(!uses(100_000_001, 1_000_000));
        assert!(uses(100_000_001, 20_833));
        // The unit of time is a millisecond, unless the file says otherwise.
        let scale = |info: &[u8]| Head::new(&file(&[element(INFO, info), cluster()])).timestamp_scale;
        assert_eq!(scale(&element(TIMESTAMP_SCALE, &[0x51, 0x61])), 20_833);
        assert_eq!([scale(&[]), scale(&element(TIMESTAMP_SCALE, &[0]))], [1_000_000; 2]);
    }

    #[test]
    fn nonsense_has_no_index() {
        let mut noise = 1_u32;
        let mut bytes = [0; 300].map(|_| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        });
        for length in 0..bytes.len() {
            assert_eq!(looked_for(&bytes[..length], length, 0), (false, vec![]));
            // And nothing of it may matter to what is otherwise in order.
            let list = element(SEEK_HEAD, &bytes[..length]);
            let bytes_of_file = file(&[list, tracks(), bytes[..length].to_vec()]);
            looked_for(&bytes_of_file, bytes_of_file.len(), 0);
            bytes.rotate_left(1);
            is_used(&element(CUES, &bytes), 1, 1_000_000);
        }
    }
}

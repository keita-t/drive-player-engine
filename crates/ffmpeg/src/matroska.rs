//! What FFmpeg does not tell about a Matroska file before the first seek: whether it has an index, and of what.
//!
//! FFmpeg only looks for the index when it needs it, as that usually lies at the end of the file. But where it is stands at the
//! beginning, among the first bytes, which have been read by then.

use std::iter;

const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114d_9b74;
const SEEK: u32 = 0x4dbb;
const SEEK_ID: u32 = 0x53ab;
const SEEK_POSITION: u32 = 0x53ac;
const TRACKS: u32 = 0x1654_ae6b;
const TRACK_ENTRY: u32 = 0xae;
const TRACK_NUMBER: u32 = 0xd7;
const TRACK_TYPE: u32 = 0x83;
const CLUSTER: u32 = 0x1f43_b675;
const CUES: u32 = 0x1c53_bb6b;
const CUE_POINT: u32 = 0xbb;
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
        Some(Element { id: u32::try_from(id).ok()?, start, inside, content: &left[..size.min(left.len())] })
    })
}

/// The number that `bytes` begin with, which tells by its first bit that is set how many bytes it has, and that.
fn variable(bytes: &[u8]) -> Option<(u64, usize)> {
    let length = bytes.first()?.leading_zeros() as usize + 1;
    let number = bytes.get(..length).filter(|_| length <= 8)?;
    Some((number.iter().fold(0, |number, byte| number << 8 | u64::from(*byte)), length))
}

/// What the first bytes of a file tell.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Head {
    /// Where the index is, if the file says so before the sound begins. An index that only turns up behind the sound is of no use.
    pub index: Option<u64>,
    /// The numbers of the audio tracks, in order.
    pub audio_tracks: Vec<u64>,
}

impl Head {
    pub fn new(bytes: &[u8]) -> Self {
        let mut head = Self::default();
        let Some(segment) = elements(bytes).find(|element| element.id == SEGMENT) else { return head };
        for element in elements(segment.content) {
            match element.id {
                SEEK_HEAD => {
                    let place = element
                        .children(SEEK)
                        .find(|seek| seek.child(SEEK_ID) == Some(CUES.into()))
                        .and_then(|seek| seek.child(SEEK_POSITION));
                    head.index = head.index.or(place.map(|place| place.saturating_add(segment.inside as u64)));
                }
                CUES => head.index = Some((segment.inside + element.start) as u64),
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

/// Whether the index that `bytes` begin with has places of the track of that number.
pub(crate) fn index_has(bytes: &[u8], track: u64) -> bool {
    elements(bytes).next().filter(|index| index.id == CUES).is_some_and(|index| {
        index
            .children(CUE_POINT)
            .any(|point| point.children(CUE_TRACK_POSITIONS).any(|positions| positions.child(CUE_TRACK) == Some(track)))
    })
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn the_beginning_tells_where_the_index_is_and_what_the_tracks_are() {
        let entry = |id: u32, place: [u8; 2]| {
            element(SEEK, &[element(SEEK_ID, &id.to_be_bytes()), element(SEEK_POSITION, &place)].concat())
        };
        let seek_head = element(SEEK_HEAD, &[entry(TRACKS, [0, 50]), entry(CUES, [3, 0])].concat());
        let tracks = element(TRACKS, &[track(1, 1), track(4, 2), track(7, 17), track(9, 2)].concat());
        // Places are counted from where the content of the segment begins.
        let inside = file(&[]).len() as u64;
        let head = Head::new(&file(&[seek_head, tracks]));
        assert_eq!(head, Head { index: Some(inside + 3 * 256), audio_tracks: vec![4, 9] });
    }

    #[test]
    fn an_index_counts_if_it_comes_before_the_sound() {
        let (void, index, cluster) = (element(0xec, &[0; 9]), element(CUES, &[]), element(CLUSTER, &[0; 20]));
        let place = (file(&[]).len() + void.len()) as u64;
        assert_eq!(Head::new(&file(&[void.clone(), index.clone(), cluster.clone()])).index, Some(place));
        assert_eq!(Head::new(&file(&[void, cluster, index])).index, None);
    }

    #[test]
    fn an_index_is_of_certain_tracks() {
        let point = |track: u8| element(CUE_POINT, &element(CUE_TRACK_POSITIONS, &element(CUE_TRACK, &[track])));
        let index = element(CUES, &[point(1), point(1), point(3)].concat());
        assert_eq!([1, 2, 3].map(|track| index_has(&index, track)), [true, false, true]);
        // Only the beginning of it was read.
        assert!(index_has(&index[..index.len() - 1], 1));
        assert!(!index_has(&element(CLUSTER, &point(1)), 1));
    }

    #[test]
    fn nonsense_has_no_index() {
        let mut noise = 1_u32;
        let mut bytes = [0; 300].map(|_| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        });
        for length in 0..bytes.len() {
            assert_eq!(Head::new(&bytes[..length]), Head::default());
            // And nothing of it may matter to what is otherwise in order.
            let _ = Head::new(&file(&[bytes[..length].to_vec()]));
            bytes.rotate_left(1);
            index_has(&element(CUES, &bytes), 1);
        }
    }
}

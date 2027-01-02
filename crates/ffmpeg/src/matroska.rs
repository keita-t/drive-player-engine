//! Where a Matroska file says that it has an index.

use std::ops::Range;

/// What every such file begins with.
pub(crate) const HEADER: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];
/// The IDs of an index, and of tags.
const CUES: [u8; 4] = [0x1c, 0x53, 0xbb, 0x6b];
const TAGS: [u8; 4] = [0x12, 0x54, 0xc3, 0x67];

const SEGMENT: u64 = 0x1853_8067;
const SEEK_HEAD: u64 = 0x114d_9b74;
const SEEK: u64 = 0x4dbb;
const SEEK_ID: u64 = 0x53ab;
const VOID: u64 = 0xec;
const CHECKSUM: u64 = 0xbf;

/// Has the list of what is where, which a Matroska file begins with, call the index tags. `bytes` are the first ones of any file.
/// Nothing is changed but the ID in that one place, and nothing at all if the list is not found, or not whole.
pub(crate) fn call_index_tags(bytes: &mut [u8]) {
    if let Some(place) = listed_index(bytes) {
        bytes[place].copy_from_slice(&TAGS);
    }
}

/// Where the ID of the index is in that list.
fn listed_index(bytes: &[u8]) -> Option<Range<usize>> {
    if !bytes.starts_with(&HEADER) {
        return None;
    }
    let (_, header) = element(bytes, 0)?;
    let (_, segment) = element(bytes, header.end).filter(|(id, _)| *id == SEGMENT)?;
    // Nothing else may come before it.
    let mut elements = elements(bytes, segment).skip_while(|(id, _)| [VOID, CHECKSUM].contains(id));
    let (_, list) = elements.next().filter(|(id, list)| *id == SEEK_HEAD && list.end <= bytes.len())?;
    let entries = self::elements(bytes, list).filter(|(id, _)| *id == SEEK);
    let mut ids = entries.flat_map(|(_, entry)| self::elements(bytes, entry)).filter(|(id, _)| *id == SEEK_ID);
    ids.find(|(_, id)| bytes.get(id.clone()) == Some(&CUES)).map(|(_, id)| id)
}

/// The elements in a part of `bytes`, one after the other: their IDs, and where that is which they hold.
fn elements(bytes: &[u8], part: Range<usize>) -> impl Iterator<Item = (u64, Range<usize>)> {
    let mut at = part.start;
    std::iter::from_fn(move || {
        let (id, content) = element(bytes, at).filter(|(_, content)| content.end <= part.end)?;
        at = content.end;
        Some((id, content))
    })
}

fn element(bytes: &[u8], at: usize) -> Option<(u64, Range<usize>)> {
    let (id, size) = number(bytes, at)?;
    let (length, start) = number(bytes, size)?;
    // The first bit that is set marks how long the number is itself. Where all others are set too, the length is not known.
    let mark = 1_u64 << (7 * (start - size));
    let length = if length == 2 * mark - 1 { u64::MAX } else { length - mark };
    Some((id, start..start.saturating_add(usize::try_from(length).unwrap_or(usize::MAX))))
}

/// The number at a place, which tells by its first bit that is set how many bytes it has, and where it ends.
fn number(bytes: &[u8], at: usize) -> Option<(u64, usize)> {
    let end = at + bytes.get(at)?.leading_zeros() as usize + 1;
    let number = bytes.get(at..end).filter(|number| number.len() <= 8)?;
    Some((number.iter().fold(0, |number, byte| number << 8 | u64::from(*byte)), end))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An element with its length in `digits` bytes.
    fn element(id: &[u8], content: &[u8], digits: usize) -> Vec<u8> {
        let length = (1_u64 << (7 * digits) | content.len() as u64).to_be_bytes();
        [id, &length[8 - digits..], content].concat()
    }

    fn list(ids: &[[u8; 4]], digits: usize) -> Vec<u8> {
        let entry = |id: &[u8; 4]| {
            let content = [element(&[0x53, 0xab], id, digits), element(&[0x53, 0xac], &[9], digits)].concat();
            element(&[0x4d, 0xbb], &content, digits)
        };
        element(&[0x11, 0x4d, 0x9b, 0x74], &ids.iter().map(entry).collect::<Vec<_>>().concat(), digits)
    }

    /// A file of which the segment has no stated length, or one.
    fn file(content: &[u8], is_stated: bool) -> Vec<u8> {
        let header = element(&HEADER, &[1, 2, 3], 1);
        let segment = [0x18, 0x53, 0x80, 0x67];
        let segment = if is_stated { element(&segment, content, 8) } else { [&segment[..], &[0xff], content].concat() };
        [header, segment].concat()
    }

    fn changed(bytes: &[u8]) -> Vec<u8> {
        let mut bytes = bytes.to_vec();
        call_index_tags(&mut bytes);
        bytes
    }

    const TRACKS: [u8; 4] = [0x16, 0x54, 0xae, 0x6b];

    #[test]
    fn the_index_is_called_tags_in_the_list_and_nowhere_else() {
        // An index, and sound in which a list seems to be.
        let rest = [element(&CUES, &[7; 30], 1), element(&[0x1f, 0x43, 0xb6, 0x75], &list(&[CUES], 1), 1)].concat();
        for digits in [1, 2, 8] {
            for padding in [vec![], element(&[0xbf], &[1; 4], 1), element(&[0xec], &list(&[CUES], 1), 2)] {
                for is_stated in [false, true] {
                    let with = |ids: &[[u8; 4]]| file(&[&padding[..], &list(ids, digits), &rest].concat(), is_stated);
                    assert_eq!(changed(&with(&[TRACKS, CUES, CUES])), with(&[TRACKS, TAGS, CUES]));
                    assert_eq!(changed(&with(&[TRACKS])), with(&[TRACKS]));
                }
            }
        }
    }

    #[test]
    fn nothing_is_changed_if_that_is_not_a_list_for_certain() {
        let begin = file(&list(&[TRACKS, CUES], 1), false);
        // Not all of the list was read.
        for length in 0..begin.len() {
            assert_eq!(changed(&begin[..length]), begin[..length]);
        }
        // It is not in the place for it, or not in a Matroska file.
        for bytes in [
            file(&[element(&TRACKS, &[5; 9], 1), list(&[CUES], 1)].concat(), false),
            [&b"RIFF"[..], &begin].concat(),
            [&[0], &begin[..]].concat(),
            // Something else in place of the header, and of the segment.
            [&element(&TRACKS, &[1, 2, 3], 1), &begin[HEADER.len() + 1 + 3..]].concat(),
            [element(&HEADER, &[1, 2, 3], 1), element(&TRACKS, &list(&[CUES], 1), 1)].concat(),
            list(&[CUES], 1),
        ] {
            assert_eq!(changed(&bytes), bytes);
        }
    }

    #[test]
    fn nothing_is_changed_that_reaches_out_of_what_holds_it() {
        let whole = file(&list(&[CUES], 1), false);
        let begin = file(&[], false).len();
        // The lengths of the list, and of its entry: both are too short for the ID of the index by then.
        for length in [begin + 4, begin + 4 + 1 + 2] {
            let id = whole.windows(4).position(|bytes| bytes == CUES).unwrap();
            for inside in 0..id + 4 - (length + 1) {
                let mut bytes = whole.clone();
                bytes[length] = 0x80 | inside as u8;
                assert_eq!(changed(&bytes), bytes, "{inside} bytes at {length}");
            }
        }
        // Nor does the list reach out of the file's segment.
        let mut bytes = file(&list(&[CUES], 1), true);
        bytes[begin - 1 + 7] -= 1;
        assert_eq!(changed(&bytes), bytes);
    }

    #[test]
    fn nonsense_does_no_harm() {
        let mut noise = 1_u32;
        let mut bytes = [0; 300].map(|_| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        });
        for length in 0..bytes.len() {
            for begin in [vec![], HEADER.to_vec(), file(&[], false), file(&[0x11, 0x4d, 0x9b, 0x74], false)] {
                let bytes = [&begin[..], &bytes[..length]].concat();
                assert_eq!(changed(&bytes), bytes);
            }
            bytes.rotate_left(1);
        }
    }
}

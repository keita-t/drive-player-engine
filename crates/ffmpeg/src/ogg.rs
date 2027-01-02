//! Ogg files that hold several recordings, one after the other.
//!
//! The format allows to put complete files behind each other and calls the result chained. Recorders of radio stations write such
//! files, a part for each title. FFmpeg plays them through, but takes them for one recording: it states the length of the last part
//! alone, and as the timestamps of each part begin anew, nobody can tell after a seek which of them it led to.

/// The size of the largest page: a header with 255 segments, each of 255 bytes. Within as many bytes another page begins.
pub(crate) const LARGEST_PAGE: u64 = 27 + 255 + 255 * 255;

/// What the header of a page says.
struct Page {
    /// Whether it is the first one of its stream.
    begins_stream: bool,
    /// The number of its stream, which no other one in the file has.
    stream: u32,
}

/// The pages that begin in `bytes`.
fn pages(bytes: &[u8]) -> impl Iterator<Item = Page> {
    bytes.windows(18).filter(|bytes| bytes.starts_with(b"OggS\0") && bytes[5] < 8).map(|bytes| Page {
        begins_stream: bytes[5] & 2 != 0,
        stream: u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]),
    })
}

/// Whether a file with this `beginning` and this `end` is chained. All streams of a part begin before anything else of it. So another
/// one at the end belongs to another part.
pub(crate) fn is_chained(beginning: &[u8], end: &[u8]) -> bool {
    let streams: Vec<_> = pages(beginning).take_while(|page| page.begins_stream).map(|page| page.stream).collect();
    !streams.is_empty() && pages(end).any(|page| !streams.contains(&page.stream))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(stream: u32, begins_stream: bool) -> Vec<u8> {
        let header = [&b"OggS\0"[..], &[if begins_stream { 2 } else { 0 }], &[0; 8], &stream.to_le_bytes(), &[0; 8]];
        [&header.concat()[..], &[1, 100], &[0x55; 100]].concat()
    }

    /// A part with these streams, whose pages take turns.
    fn part(streams: &[u32]) -> Vec<u8> {
        let begin = streams.iter().map(|stream| page(*stream, true));
        begin.chain((0..20).map(|number| page(streams[number % streams.len()], false))).flatten().collect()
    }

    #[test]
    fn another_stream_at_the_end_is_of_another_part() {
        for streams in [&[7][..], &[7, 8, 9]] {
            let bytes = part(streams);
            assert!(!is_chained(&bytes, &bytes), "streams side by side are no chain");
            assert!(!is_chained(&bytes, &bytes[bytes.len() - 500..]));
            let chained = [&bytes[..], &part(&[10])].concat();
            assert!(is_chained(&chained, &chained));
            assert!(is_chained(&chained, &chained[chained.len() - 500..]));
        }
    }

    #[test]
    fn what_has_no_beginning_is_no_chain() {
        let bytes = part(&[7]);
        let cut = &bytes[page(7, true).len()..];
        for (beginning, end) in [(cut, &bytes[..]), (&[][..], &bytes[..]), (&bytes[..], &[][..]), (b"OggS", b"OggS")] {
            assert!(!is_chained(beginning, end));
        }
    }
}

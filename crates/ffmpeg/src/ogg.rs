//! The pages that an Ogg file consists of.

use std::{cmp::Reverse, io, ops::Range};

use drive_player_engine::ByteSource;

/// How large the header of a page is without its table of segments, and with the largest one.
const HEADER: usize = 27;
pub(crate) const LARGEST_HEADER: u64 = HEADER as u64 + 255;

/// The size of the largest page: each of its segments has up to 255 bytes. Within as many bytes another one begins.
pub(crate) const LARGEST_PAGE: u64 = LARGEST_HEADER + 255 * 255;

/// How much is read at first to find a page, which is more than most of them have.
const USUAL_PAGES: usize = 16 * 1024;

/// What the header of a page says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Page {
    /// Where it is in the file.
    pub at: u64,
    pub end: u64,
    /// Whether it begins with the rest of a packet from the page before.
    pub is_continued: bool,
    /// Whether it is the first one of its stream, and the last one.
    pub begins_stream: bool,
    pub ends_stream: bool,
    /// The time at which it ends, as its codec counts. It is 0 for those that have no sound yet.
    pub time: i64,
    /// How many packets end on it.
    pub packets: usize,
    /// The number of its stream. Those that follow each other in a file have different ones.
    pub stream: u32,
}

impl Page {
    /// The page that `bytes` begin with, which are at `at` in the file, and of which there may be less than all of the page.
    pub fn parse(bytes: &[u8], at: u64) -> Option<Self> {
        let header = bytes.get(..HEADER).filter(|header| header.starts_with(b"OggS\0") && header[5] < 8)?;
        let segments = bytes[HEADER..].get(..usize::from(header[26]))?;
        let size = HEADER + segments.len() + segments.iter().map(|size| usize::from(*size)).sum::<usize>();
        Some(Self {
            at,
            end: at + size as u64,
            is_continued: header[5] & 1 != 0,
            begins_stream: header[5] & 2 != 0,
            ends_stream: header[5] & 4 != 0,
            time: i64::from_le_bytes(header[6..14].try_into().ok()?),
            // Each segment but the last one of a packet is of the largest size.
            packets: segments.iter().filter(|size| **size < 255).count(),
            stream: u32::from_le_bytes(header[14..18].try_into().ok()?),
        })
    }

    /// Whether it is really a page, of which the `bytes` are all. The same ones as at its beginning can also be a part of something
    /// else.
    fn is_sound(&self, bytes: &[u8]) -> bool {
        // The checksum is one of the page with zeros in its place.
        let stated = &bytes[22..26];
        let bytes = bytes[..22].iter().chain(&[0; 4]).chain(&bytes[26..]);
        bytes.fold(0, |sum, byte| sum << 8 ^ CHECKSUMS[(sum >> 24) as usize ^ usize::from(*byte)])
            == checksum_in(stated)
    }
}

fn checksum_in(bytes: &[u8]) -> u32 {
    bytes.iter().rev().fold(0, |sum, byte| sum << 8 | u32::from(*byte))
}

/// Those of every byte alone.
const CHECKSUMS: [u32; 256] = {
    let (mut table, mut byte) = ([0; 256], 0);
    while byte < 256 {
        let (mut sum, mut bit) = ((byte as u32) << 24, 0);
        while bit < 8 {
            sum = sum << 1 ^ if sum >> 31 == 1 { 0x04c1_1db7 } else { 0 };
            bit += 1;
        }
        table[byte] = sum;
        byte += 1;
    }
    table
};

/// Where in `bytes` something begins that looks like a page, with its header. The `bytes` are at `at` in the file.
fn candidates(bytes: &[u8], at: u64) -> impl Iterator<Item = (usize, Page)> {
    let begins = bytes.windows(5).enumerate().filter(|(_, begin)| begin == b"OggS\0");
    begins.filter_map(move |(index, _)| Page::parse(&bytes[index..], at + index as u64).map(|page| (index, page)))
}

/// The last page in `bytes`, which are the end of a file.
pub(crate) fn last_page(bytes: &[u8]) -> Option<Page> {
    // A page can have others inside, in a tag for example. Those begin later and do not end later.
    let mut candidates: Vec<_> = candidates(bytes, 0).filter(|(_, page)| page.end <= bytes.len() as u64).collect();
    candidates.sort_by_key(|(index, page)| (Reverse(page.end), *index));
    candidates.into_iter().find(|(index, page)| page.is_sound(&bytes[*index..page.end as usize])).map(|(_, page)| page)
}

/// A file whose pages are looked for, wherever that is.
pub(crate) struct Pages<'a> {
    bytes: &'a dyn ByteSource,
    size: u64,
    /// What was read last, and where that is.
    window: Vec<u8>,
    at: u64,
}

impl<'a> Pages<'a> {
    pub fn new(bytes: &'a dyn ByteSource, size: u64) -> Self {
        Self { bytes, size, window: Vec::new(), at: 0 }
    }

    /// The first page that begins at `at` or after it.
    pub fn after(&mut self, at: u64) -> io::Result<Option<Page>> {
        let mut from = at;
        while from < self.size {
            self.look(from, USUAL_PAGES)?;
            let Some((_, page)) = candidates(&self.window, from).next() else {
                // One may begin with the last bytes, or with what is not all there.
                let seen = self.at + self.window.len() as u64;
                if seen == self.size {
                    return Ok(None);
                }
                from = seen.saturating_sub(LARGEST_HEADER).max(from + 1);
                continue;
            };
            if page.end <= self.size {
                let size = (page.end - page.at) as usize;
                self.look(page.at, size)?;
                if page.is_sound(&self.window[..size]) {
                    return Ok(Some(page));
                }
            }
            from = page.at + 1;
        }
        Ok(None)
    }

    /// The last page of the file.
    pub fn last(&mut self) -> io::Result<Option<Page>> {
        let from = self.size.saturating_sub(LARGEST_PAGE);
        self.look(from, LARGEST_PAGE as usize)?;
        let moved = |page: Page| Page { at: from + page.at, end: from + page.end, ..page };
        Ok(last_page(&self.window).map(moved))
    }

    /// Has so many bytes from `at` on in the window, as far as there are any.
    fn look(&mut self, at: u64, count: usize) -> io::Result<()> {
        // What is before that is not needed any more.
        match at.checked_sub(self.at).map(|passed| passed as usize).filter(|passed| *passed <= self.window.len()) {
            Some(passed) => drop(self.window.drain(..passed)),
            None => self.window.clear(),
        }
        self.at = at;
        let mut filled = self.window.len();
        self.window.resize(filled.max((self.size - at).min(count as u64) as usize), 0);
        while filled < self.window.len() {
            match self.bytes.read_at(self.at + filled as u64, &mut self.window[filled..])? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                count => filled += count,
            }
        }
        Ok(())
    }

    /// Where the recording ends that begins at `start`, if `last` is the last page of the file, and whether there is sound in it.
    pub fn end_of_recording(&mut self, start: u64, last: Page) -> io::Result<(Range<u64>, bool)> {
        // All streams of a recording begin before anything else of it.
        let (mut streams, mut inside) = (Vec::new(), start);
        while let Some(next) = self.after(inside)?.filter(|next| next.begins_stream || streams.is_empty()) {
            streams.push(next.stream);
            inside = next.end;
        }
        if streams.is_empty() || streams.contains(&last.stream) {
            return Ok((start..self.size, last.time != 0));
        }
        let mut outside = last.at;
        loop {
            let Some(found) = self.last_of(&streams, inside, outside)? else {
                // There is nothing but its beginning.
                return Ok((start..inside, false));
            };
            match self.around(found, inside)? {
                // Then it was nothing of this recording, and what it is in is not either.
                Some(outer) => outside = outer.at,
                None => return Ok((start..found.end, found.time != 0)),
            }
        }
    }

    /// The last page of these streams that can be found between `inside`, where they still are, and `outside`, where they are not.
    /// It may be inside of a page of something else.
    fn last_of(&mut self, streams: &[u32], mut inside: u64, mut outside: u64) -> io::Result<Option<Page>> {
        let (mut last, mut step) = (None, LARGEST_PAGE);
        while inside + LARGEST_PAGE < outside {
            // At first it goes on in larger and larger steps, as what is looked for may be close and the file long. From then on it is
            // between two places.
            let middle = inside.midpoint(outside).min(inside + step);
            match self.after(middle)?.filter(|page| streams.contains(&page.stream)) {
                Some(page) => (last, inside, step) = (Some(page), page.end, 2 * step),
                None => outside = middle,
            }
        }
        // That may have been something inside of a page. But from one page to the next nothing is missed.
        while let Some(page) = self.after(inside)?.filter(|page| streams.contains(&page.stream)) {
            (last, inside) = (Some(page), page.end);
        }
        Ok(last)
    }

    /// The page that `page` is inside of, if it is in a tag for example. There is none that begins before `from`.
    fn around(&mut self, page: Page, from: u64) -> io::Result<Option<Page>> {
        let from = from.max(page.at.saturating_sub(LARGEST_PAGE));
        self.look(from, (page.end - from) as usize)?;
        let before = candidates(&self.window, from).map(|(_, other)| other).take_while(|other| other.at < page.at);
        let around = before.filter(|other| (page.end..=self.size).contains(&other.end));
        for other in around.collect::<Vec<_>>() {
            self.look(from, (other.end - from) as usize)?;
            if other.is_sound(&self.window[(other.at - from) as usize..(other.end - from) as usize]) {
                return Ok(Some(other));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A page whose content is `inside`.
    fn page(stream: u32, begins_stream: bool, time: i64, inside: &[u8]) -> Vec<u8> {
        let flags = if begins_stream { 2 } else { 0 };
        let header = [&b"OggS\0"[..], &[flags], &time.to_le_bytes(), &stream.to_le_bytes(), &[0; 8]].concat();
        let (full, rest) = (inside.len() / 255, inside.len() % 255);
        let mut page = [&header[..], &[full as u8 + 1], &vec![255; full], &[rest as u8], inside].concat();
        let sum = page.iter().fold(0, |sum: u32, byte| sum << 8 ^ CHECKSUMS[(sum >> 24) as usize ^ usize::from(*byte)]);
        page[22..26].copy_from_slice(&sum.to_le_bytes());
        page
    }

    /// A recording with these streams, whose pages take turns.
    fn recording(streams: &[u32], pages: usize, size: usize) -> Vec<u8> {
        let begin = streams.iter().map(|stream| page(*stream, true, 0, &[0x55; 30]));
        let others = (0..pages).map(|number| {
            page(streams[number % streams.len()], false, 1 + number as i64, &vec![number as u8; size + number % 7])
        });
        begin.chain(others).flatten().collect()
    }

    /// A file that keeps track of how much of it is read.
    struct File(Vec<u8>, Mutex<(usize, usize)>);

    impl ByteSource for File {
        fn open(&self) -> io::Result<u64> {
            Ok(self.0.len() as u64)
        }

        fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
            let count = buffer.len().min(self.0.len() - position as usize);
            buffer[..count].copy_from_slice(&self.0[position as usize..][..count]);
            let mut read = self.1.lock().unwrap();
            *read = (read.0 + 1, read.1 + count);
            Ok(count)
        }
    }

    /// Checks that these recordings are found if they follow each other, and says how many reads that took, and of how much.
    fn find(recordings: &[Vec<u8>]) -> (usize, usize) {
        let file = File(recordings.concat(), Mutex::default());
        let mut pages = Pages::new(&file, file.0.len() as u64);
        let (last, mut start) = (pages.last().unwrap().unwrap(), 0);
        for recording in recordings {
            let end = start + recording.len() as u64;
            assert_eq!(pages.end_of_recording(start, last).unwrap(), (start..end, true));
            start = end;
        }
        *file.1.lock().unwrap()
    }

    #[test]
    fn every_recording_is_found_without_reading_all_of_them() {
        let recordings = [
            recording(&[1], 3_000, 4_000),
            recording(&[2], 1, 10),
            recording(&[3], 2, 1),
            recording(&[4, 5], 400, 60_000),
            recording(&[6], 50, 700),
            recording(&[7], 2_500, 4_100),
        ];
        let (reads, bytes) = find(&recordings);
        assert!(reads < 200 && bytes < recordings.concat().len() / 10, "{reads} reads of {bytes} bytes");
    }

    /// As where a tag has a file in it. What only looks like a page is none either.
    #[test]
    fn what_is_inside_of_a_page_is_not_taken_for_one() {
        let other = recording(&[9], 3, 50);
        let lookalike = &page(9, false, 5, &[1; 40])[..60];
        for inside in [&other[..], lookalike, b"OggS\0", b"OggS\0\0"] {
            let with = |more: usize| [&vec![0; 300][..], inside, &vec![0; more]].concat();
            for more in [0, 20_000] {
                let first = [page(1, true, 0, &[0; 30]), page(1, false, 0, &with(more)), recording(&[1], 900, 200)];
                let last = [page(2, true, 0, &[0; 30]), page(2, false, 700, &with(more))].concat();
                find(&[first.concat(), last.clone()]);
                assert_eq!(last_page(&last).map(|page| (page.stream, page.time)), Some((2, 700)));
            }
        }
    }

    /// The header of something that would be as large, with its content left out.
    fn header_of(stream: u32, size: usize) -> Vec<u8> {
        let segments = (size - HEADER).div_ceil(256);
        let content = size - HEADER - segments;
        let mut header = page(stream, false, 1, &[])[..HEADER].to_vec();
        header[26] = segments as u8;
        header.extend((0..segments).map(|index| (content - 255 * index).min(255) as u8));
        header
    }

    #[test]
    fn a_header_says_how_many_packets_end_there() {
        let mut header = page(7, false, 5_000, &[])[..HEADER].to_vec();
        header[26] = 5;
        assert_eq!(Page::parse(&header, 0), None, "there is more of it");
        // Two packets, and the beginning of another one.
        header.extend([255, 10, 0, 255, 255, 1, 2, 3]);
        assert_eq!(Page::parse(&header, 0).map(|page| (page.time, page.packets)), Some((5_000, 2)));
    }

    #[test]
    fn what_has_another_checksum_is_no_page() {
        // It would be the last one, and all behind it a part of it.
        let real = [page(1, false, 7, &[1; 500]), page(1, false, 8, &[2; 700])].concat();
        let mut bytes = [page(1, true, 0, &[0; 30]), real.clone()].concat();
        let at = 200;
        let header = header_of(9, bytes.len() - at);
        bytes[at..][..header.len()].copy_from_slice(&header);
        assert_eq!(Page::parse(&bytes[at..], 0).unwrap().end as usize, bytes.len() - at);
        assert_eq!(last_page(&bytes).map(|page| (page.stream, page.time)), Some((1, 8)));
        // Nor does it make the last page of a recording one that is inside of something else.
        let lookalike = [&[0; 100][..], &header_of(9, 2_000)].concat();
        let end = [page(1, false, 9, &lookalike), page(1, false, 10, &[3; 400])].concat();
        find(&[[recording(&[1], 90, 4_000), end].concat(), recording(&[2], 90, 4_000)]);

        // The one that it is inside of is damaged by that.
        let file = File(bytes, Mutex::default());
        let next = Pages::new(&file, file.0.len() as u64).after(60).unwrap();
        assert_eq!(next.map(|page| page.time), Some(8));
    }

    #[test]
    fn a_page_is_found_wherever_it_begins() {
        for before in (USUAL_PAGES - 300..USUAL_PAGES + 10).step_by(7) {
            let file = File([vec![0; before], recording(&[1], 2, 60_000)].concat(), Mutex::default());
            let found = Pages::new(&file, file.0.len() as u64).after(0).unwrap();
            assert_eq!(found.map(|page| page.at), Some(before as u64));
        }
    }

    #[test]
    fn a_damaged_page_is_passed_over() {
        let mut bytes = recording(&[1], 300, 4_000);
        bytes[500_000..600_000].fill(0);
        find(&[bytes, recording(&[2], 30, 400)]);
    }

    #[test]
    fn where_there_is_no_sound_is_told() {
        let silent = [page(1, true, 0, &[0; 30]), page(1, false, 0, &[0; 3_000])].concat();
        for recordings in [[silent.clone(), recording(&[2], 9, 90)], [recording(&[2], 9, 90), silent]] {
            let file = File(recordings.concat(), Mutex::default());
            let mut pages = Pages::new(&file, file.0.len() as u64);
            let last = pages.last().unwrap().unwrap();
            let (first, has_sound) = pages.end_of_recording(0, last).unwrap();
            assert_eq!((first.end, has_sound), (recordings[0].len() as u64, recordings[0].len() < 3_000));
            assert_eq!(pages.end_of_recording(first.end, last).unwrap().1, recordings[1].len() < 3_000);
        }
    }

    #[test]
    fn what_is_no_ogg_has_no_pages() {
        for bytes in [vec![], vec![0; 200_000], b"OggS".to_vec(), page(1, true, 0, &[0; 30])[..50].to_vec()] {
            let file = File(bytes, Mutex::default());
            let mut pages = Pages::new(&file, file.0.len() as u64);
            assert_eq!((pages.after(0).unwrap(), pages.last().unwrap()), (None, None));
        }
    }
}

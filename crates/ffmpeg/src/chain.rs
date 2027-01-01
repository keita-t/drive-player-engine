//! Ogg files that hold several recordings, one after the other.
//!
//! The format allows to put complete files behind each other and calls the result chained. Recorders of radio stations
//! write such files, a part for each title. FFmpeg plays them through, but takes them for one recording: it states the
//! length of the last part alone, its clock starts over with each of them, and it does not find its way back from one to
//! another. So the parts are found here, by looking at a few of the file's pages, and each is opened as a media of its own.

use std::{io, ops::Range, sync::Arc};

use drive_player_engine::{AudioReader, ByteSource, Length, MediaError, MediaInfo, PcmBlock};

/// A page's header without the table of its segments.
const HEADER: usize = 27;

/// The size of the largest page: 255 segments of 255 bytes. Within as many bytes another page begins.
const LARGEST_PAGE: usize = HEADER + 255 + 255 * 255;

/// What the header of a page says.
#[derive(Clone, Copy)]
struct Page {
    /// Where it begins and ends in the file.
    at: u64,
    end: u64,
    /// The stream it belongs to. The streams of all parts have different numbers.
    stream: u32,
    /// Whether it is the first of its stream. A part begins with such a page for each stream it has.
    begins_stream: bool,
}

impl Page {
    /// The page that `bytes`, which are at `at`, begin with.
    fn parse(bytes: &[u8], at: u64) -> Option<Self> {
        if !bytes.starts_with(b"OggS\0") || bytes.len() < HEADER || bytes[5] > 7 {
            return None;
        }
        let segments = bytes.get(HEADER..HEADER + usize::from(bytes[26]))?;
        let size = HEADER + segments.len() + segments.iter().map(|size| usize::from(*size)).sum::<usize>();
        Some(Self {
            at,
            end: at + size as u64,
            stream: u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]),
            begins_stream: bytes[5] & 2 != 0,
        })
    }
}

/// The pages of a file, read only where somebody looks.
struct Pages<'a> {
    bytes: &'a dyn ByteSource,
    size: u64,
    /// The bytes read last, and where they are.
    window: Vec<u8>,
    window_at: u64,
}

impl Pages<'_> {
    /// Fills the window with the bytes from `at` on, as many as the whole header of the next page is surely among.
    fn look(&mut self, at: u64) -> io::Result<()> {
        let size = self.size.saturating_sub(at).min((LARGEST_PAGE + HEADER + 255) as u64);
        self.window.resize(size as usize, 0);
        self.window_at = at;
        let mut filled = 0;
        while filled < self.window.len() {
            match self.bytes.read_at(at + filled as u64, &mut self.window[filled..])? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                count => filled += count,
            }
        }
        Ok(())
    }

    /// The page that begins at this byte of the window, if one does.
    fn parse(&self, index: usize) -> Option<Page> {
        Page::parse(&self.window[index..], self.window_at + index as u64)
    }

    /// The first page that begins at `at` or after it.
    fn after(&mut self, at: u64) -> io::Result<Option<Page>> {
        let seen = at
            .checked_sub(self.window_at)
            .and_then(|index| (index as usize..self.window.len()).find_map(|index| self.parse(index)));
        if seen.is_some() {
            return Ok(seen);
        }
        self.look(at)?;
        Ok((0..self.window.len()).find_map(|index| self.parse(index)))
    }

    /// The last page of the file.
    fn last(&mut self) -> io::Result<Option<Page>> {
        self.look(self.size.saturating_sub(LARGEST_PAGE as u64))?;
        Ok((0..self.window.len()).rev().find_map(|index| self.parse(index)))
    }
}

/// Where the parts of an Ogg file are. Most have one.
pub(crate) fn parts(bytes: &dyn ByteSource, size: u64) -> io::Result<Vec<Range<u64>>> {
    let mut pages = Pages { bytes, size, window: Vec::new(), window_at: 0 };
    let (mut parts, mut start) = (Vec::new(), 0);
    let Some(last) = pages.last()? else {
        parts.push(0..size);
        return Ok(parts);
    };
    loop {
        // All streams of a part begin before anything else of it.
        let (mut streams, mut inside) = (Vec::new(), start);
        while let Some(page) = pages.after(inside)?.filter(|page| page.begins_stream) {
            streams.push(page.stream);
            inside = page.end;
        }
        if streams.is_empty() || streams.contains(&last.stream) {
            parts.push(start..size);
            return Ok(parts);
        }
        // Halfway between a page of this part and one that is not there is either one or the other.
        let mut outside = last.at;
        while inside + (LARGEST_PAGE as u64) < outside {
            let middle = inside.midpoint(outside);
            match pages.after(middle)?.filter(|page| streams.contains(&page.stream)) {
                Some(page) => inside = page.end,
                None => outside = middle,
            }
        }
        while let Some(page) = pages.after(inside)?.filter(|page| streams.contains(&page.stream)) {
            inside = page.end;
        }
        parts.push(start..inside);
        start = inside;
    }
}

/// A part of a file as if it were all of it.
pub(crate) struct Part {
    pub bytes: Arc<dyn ByteSource>,
    pub range: Range<u64>,
}

impl ByteSource for Part {
    fn open(&self) -> io::Result<u64> {
        Ok(self.range.end - self.range.start)
    }

    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let from = self.range.start + position;
        let count = buffer.len().min(self.range.end.saturating_sub(from) as usize);
        if count == 0 { Ok(0) } else { self.bytes.read_at(from, &mut buffer[..count]) }
    }

    fn cancel(&self) {
        self.bytes.cancel();
    }
}

/// One of the recordings of a [`Chain`].
struct Link {
    reader: Box<dyn AudioReader>,
    /// The number its first frame has in the chain.
    first: u64,
    /// Whether the reader is no longer at its first frame.
    moved: bool,
}

/// Several recordings, read as one.
pub(crate) struct Chain {
    info: MediaInfo,
    links: Vec<Link>,
    /// Which one is being read.
    turn: usize,
}

impl Chain {
    pub fn new(readers: Vec<Box<dyn AudioReader>>) -> Result<Self, MediaError> {
        let mut info = readers.first().map(|reader| reader.info().clone()).ok_or_else(|| no_link("is there"))?;
        let (mut links, mut first) = (Vec::new(), 0);
        for reader in readers {
            let Length::Exact(length) = reader.info().length else { return Err(no_link("says how long it is")) };
            if (reader.info().sample_rate, &reader.info().speakers) != (info.sample_rate, &info.speakers) {
                return Err(MediaError::Unsupported("its rate or channels change on the way".into()));
            }
            links.push(Link { reader, first, moved: false });
            first += length;
        }
        info.length = Length::Exact(first);
        Ok(Self { info, links, turn: 0 })
    }
}

fn no_link(what: &str) -> MediaError {
    MediaError::Corrupt(format!("it consists of parts, and not each of them {what}"))
}

impl AudioReader for Chain {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn seek(&mut self, frame: u64) -> Result<u64, MediaError> {
        self.turn = self.links.partition_point(|link| link.first <= frame) - 1;
        let is_last = self.turn + 1 == self.links.len();
        let link = &mut self.links[self.turn];
        link.moved = true;
        let at = link.first + link.reader.seek(frame - link.first)?;
        // A part that is shorter than it says is not the end: the next one is still to come.
        Ok(if is_last { at } else { frame })
    }

    fn read(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError> {
        loop {
            let link = &mut self.links[self.turn];
            link.moved = true;
            if link.reader.read(block)? {
                block.start += link.first;
                return Ok(true);
            }
            let Some(next) = self.links.get_mut(self.turn + 1) else { return Ok(false) };
            if next.moved {
                next.reader.seek(0)?;
            }
            self.turn += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A file in memory that counts how often it is read from.
    struct File {
        bytes: Vec<u8>,
        reads: AtomicUsize,
    }

    impl ByteSource for File {
        fn open(&self) -> io::Result<u64> {
            Ok(self.bytes.len() as u64)
        }

        fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let rest = &self.bytes[position as usize..];
            let count = rest.len().min(buffer.len());
            buffer[..count].copy_from_slice(&rest[..count]);
            Ok(count)
        }
    }

    fn page(stream: u32, begins_stream: bool, size: usize) -> Vec<u8> {
        let mut page = b"OggS\0".to_vec();
        page.push(if begins_stream { 2 } else { 0 });
        page.extend([0; 8]);
        page.extend(stream.to_le_bytes());
        page.extend([0; 8]);
        page.push((size / 255 + 1) as u8);
        page.extend(vec![255; size / 255]);
        page.push((size % 255) as u8);
        page.extend(vec![0x55; size]);
        page
    }

    /// A part with these streams, whose pages take turns.
    fn part(streams: &[u32], pages: usize, size: usize) -> Vec<u8> {
        let begin = streams.iter().map(|stream| page(*stream, true, 30));
        begin.chain((0..pages).map(|n| page(streams[n % streams.len()], false, size + n % 7))).flatten().collect()
    }

    /// Finds the parts of `all` put behind each other, and says how many reads that took.
    fn find(all: &[Vec<u8>]) -> usize {
        let file = File { bytes: all.concat(), reads: AtomicUsize::new(0) };
        let mut at = 0;
        let expected = all.iter().map(|part| {
            at += part.len() as u64;
            at - part.len() as u64..at
        });
        assert_eq!(parts(&file, file.bytes.len() as u64).unwrap(), expected.collect::<Vec<_>>());
        file.reads.into_inner()
    }

    #[test]
    fn a_file_with_one_part_is_told_by_its_two_ends() {
        assert_eq!(find(&[part(&[7], 2_000, 4_000)]), 2);
        assert_eq!(find(&[part(&[7, 8, 9], 2_000, 4_000)]), 2, "streams side by side are not a chain");
    }

    #[test]
    fn every_part_is_found_without_reading_all_of_them() {
        let parts = [
            part(&[1], 3_000, 4_000),
            part(&[2], 1, 10),
            part(&[3], 1, 0),
            part(&[4, 5], 900, 60_000),
            part(&[6], 50, 700),
            part(&[7], 2_500, 4_100),
        ];
        let reads = find(&parts);
        assert!(reads < 60, "{reads} reads for {} bytes", parts.concat().len());
    }

    #[test]
    fn what_is_no_ogg_is_one_part() {
        for bytes in [vec![], vec![0; 200_000], b"OggS".to_vec()] {
            let file = File { bytes, reads: AtomicUsize::new(0) };
            let size = file.bytes.len() as u64;
            let found = parts(&file, size).unwrap();
            assert_eq!((found.len(), &found[0]), (1, &(0..size)));
        }
    }
}

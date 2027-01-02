//! Ogg files that hold several recordings, one after the other.
//!
//! The format allows to put complete files behind each other and calls the result chained. Recorders of radio stations write such
//! files, a recording for each title. FFmpeg plays them through as if they were one, and much goes wrong with that: it states the
//! length of the last one alone, timestamps begin anew with each of them, and a decoder does not learn that the later ones were
//! encoded in another way. So each recording is opened as the file that it is.

use std::{
    collections::VecDeque,
    io,
    ops::Range,
    sync::{Arc, Mutex, PoisonError},
};

use drive_player_engine::{AudioReader, ByteSource, Length, MediaError, MediaInfo, PcmBlock, Seeking};

use crate::{
    input::Input,
    ogg::{Page, Pages},
    reader::FfmpegReader,
};

/// How many bytes are kept of what was read last.
const KEPT: usize = 512 * 1024;

/// A file of which the bytes that were read last do not have to be read again.
///
/// What is looked at to find a recording is also needed to open it, and a part of the next one as well. Where they are short that
/// is most of the file.
struct Recent {
    bytes: Arc<dyn ByteSource>,
    /// Where each stretch is, those first that were read first.
    stretches: Mutex<VecDeque<(u64, Vec<u8>)>>,
}

impl ByteSource for Recent {
    fn open(&self) -> io::Result<u64> {
        self.bytes.open()
    }

    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        // Only one thread reads, and whoever cancels that does not need this.
        let mut stretches = self.stretches.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = stretches.iter().find_map(|(start, stretch)| {
            stretch.get(position.checked_sub(*start)? as usize..).filter(|rest| !rest.is_empty())
        });
        if let Some(kept) = kept {
            let count = kept.len().min(buffer.len());
            buffer[..count].copy_from_slice(&kept[..count]);
            return Ok(count);
        }
        // Up to where the next one begins.
        let next = stretches.iter().map(|(start, _)| *start).filter(|start| *start > position).min();
        let wanted = buffer.len().min(next.map_or(usize::MAX, |next| (next - position) as usize));
        let read = self.bytes.read_at(position, &mut buffer[..wanted])?;
        stretches.push_back((position, buffer[..read].to_vec()));
        while stretches.iter().map(|(_, stretch)| stretch.len()).sum::<usize>() > KEPT {
            stretches.pop_front();
        }
        Ok(read)
    }

    fn cancel(&self) {
        self.bytes.cancel();
    }
}

/// A part of a file as if it were all of it.
struct Part {
    bytes: Arc<dyn ByteSource>,
    range: Range<u64>,
}

impl ByteSource for Part {
    fn open(&self) -> io::Result<u64> {
        Ok(self.range.end - self.range.start)
    }

    /// Nobody asks for more than there is, by what [`open`](Self::open) says.
    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        self.bytes.read_at(self.range.start + position, buffer)
    }

    fn cancel(&self) {
        self.bytes.cancel();
    }
}

/// One of the recordings.
struct Link {
    range: Range<u64>,
    /// How many frames it has: what it says, until it was played to its end.
    frames: u64,
}

/// Several recordings, read as one.
///
/// Where they are is found out one after the other, when it is needed: in a file of some hours there can be many.
pub(crate) struct Chain {
    bytes: Arc<dyn ByteSource>,
    size: u64,
    /// The last page of the file, which tells what the last recording is.
    last: Page,
    info: MediaInfo,
    /// Those that were found so far, one behind the other from the beginning, and where the next one is looked for.
    links: Vec<Link>,
    known: u64,
    /// The one that is being read, and the number of its next frame.
    turn: usize,
    reader: FfmpegReader,
    at: u64,
}

impl Chain {
    pub fn open(bytes: Arc<dyn ByteSource>, size: u64) -> Result<Self, MediaError> {
        let bytes: Arc<dyn ByteSource> = Arc::new(Recent { bytes, stretches: Mutex::default() });
        let silent = || MediaError::Corrupt("there is no sound in it".into());
        let last = Pages::new(&*bytes, size).last()?.ok_or_else(silent)?;
        let (link, reader) = find(&bytes, size, last, 0)?.ok_or_else(silent)?;
        // Nobody has looked at the others yet, nor knows how many there are.
        let seeking = Seeking::ReadThrough { estimate: None };
        let info = MediaInfo { length: Length::Unknown, seeking, ..reader.info().clone() };
        let known = link.range.end;
        Ok(Self { bytes, size, last, info, links: vec![link], known, turn: 0, reader, at: 0 })
    }

    /// Begins with another recording, which is one of those that are known or the next one after them. Says whether there is one.
    fn begin(&mut self, turn: usize) -> Result<bool, MediaError> {
        let reader = match self.links.get(turn) {
            Some(link) => open(&self.bytes, link.range.clone())?,
            None => {
                let Some((link, reader)) = find(&self.bytes, self.size, self.last, self.known)? else {
                    self.known = self.size;
                    return Ok(false);
                };
                self.known = link.range.end;
                self.links.push(link);
                reader
            }
        };
        let info = reader.info();
        if (info.sample_rate, &info.speakers) != (self.info.sample_rate, &self.info.speakers) {
            return Err(MediaError::Unsupported("its rate or channels change on the way".into()));
        }
        (self.turn, self.reader, self.at) = (turn, reader, 0);
        Ok(true)
    }

    /// As [`seek`](AudioReader::seek).
    fn go(&mut self, frame: u64) -> Result<u64, MediaError> {
        let (mut first, mut turn) = (0, 0);
        loop {
            // Whether it ends before that. Then it is the end of the last one that is looked for.
            let is_over = turn == self.links.len() && !self.begin(turn)?;
            if is_over {
                turn -= 1;
                first -= self.links[turn].frames;
            }
            let target = frame - first;
            if is_over || target < self.links[turn].frames {
                if turn != self.turn {
                    self.begin(turn)?;
                }
                self.at = self.reader.seek(target)?;
                if is_over || self.at == target {
                    return Ok(first + self.at);
                }
                // It has fewer than it said.
                self.links[turn].frames = self.at;
            }
            first += self.links[turn].frames;
            turn += 1;
        }
    }
}

/// Opens the recording in this part of the file.
fn open(bytes: &Arc<dyn ByteSource>, range: Range<u64>) -> Result<FfmpegReader, MediaError> {
    let size = range.end - range.start;
    FfmpegReader::new(Input::open(Arc::new(Part { bytes: bytes.clone(), range }), size)?)
}

/// Finds the next recording with any sound that begins at `start` or after it, and opens it.
fn find(
    bytes: &Arc<dyn ByteSource>,
    size: u64,
    last: Page,
    mut start: u64,
) -> Result<Option<(Link, FfmpegReader)>, MediaError> {
    let mut pages = Pages::new(&**bytes, size);
    while start < last.end {
        let (range, has_sound) = pages.end_of_recording(start, last)?;
        start = range.end;
        // Where a recorder was stopped there may only be the beginning of the next one.
        if has_sound {
            let reader = open(bytes, range.clone())?;
            let frames = match reader.info().length {
                Length::Exact(frames) => frames,
                // All of them are looked at before it is concluded that it has fewer.
                _ => u64::MAX,
            };
            return Ok(Some((Link { range, frames }, reader)));
        }
    }
    Ok(None)
}

impl AudioReader for Chain {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn seek(&mut self, frame: u64) -> Result<u64, MediaError> {
        let at = self.go(frame)?;
        if self.known == self.size {
            // From now on it is the same as in any one of them.
            self.info.seeking = Seeking::Search;
        }
        Ok(at)
    }

    fn read(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError> {
        while !self.reader.read(block)? {
            self.links[self.turn].frames = self.at;
            if !self.begin(self.turn + 1)? {
                return Ok(false);
            }
        }
        self.at += (block.samples.len() / self.info.speakers.len()) as u64;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file whose bytes are the numbers of their places, and that takes note of where what is read begins and ends.
    struct Numbers(Mutex<Vec<(u64, u64)>>);

    impl ByteSource for Numbers {
        fn open(&self) -> io::Result<u64> {
            Ok(u64::MAX)
        }

        fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
            buffer.iter_mut().zip(position..).for_each(|(byte, place)| *byte = (place % 251) as u8);
            self.0.lock().unwrap().push((position, position + buffer.len() as u64));
            Ok(buffer.len())
        }
    }

    #[test]
    fn what_was_read_last_is_not_read_again() {
        let numbers = Arc::new(Numbers(Mutex::default()));
        let recent = Recent { bytes: numbers.clone(), stretches: Mutex::default() };
        // What is read for so many bytes from there.
        let read = |position: u64, count: usize| {
            let (mut bytes, mut filled) = (vec![0; count], 0);
            while filled < count {
                filled += recent.read_at(position + filled as u64, &mut bytes[filled..]).unwrap();
            }
            assert!(bytes.iter().zip(position..).all(|(byte, place)| *byte == (place % 251) as u8));
            std::mem::take(&mut *numbers.0.lock().unwrap())
        };
        assert_eq!(read(1_000, 500), [(1_000, 1_500)]);
        assert_eq!(read(3_000, 500), [(3_000, 3_500)]);
        assert_eq!(read(1_100, 400), []);
        assert_eq!(read(900, 3_000), [(900, 1_000), (1_500, 3_000), (3_500, 3_900)]);
        assert_eq!(read(900, 3_000), []);
        // Of all that only so much is kept, and the oldest is given up first.
        assert_eq!(read(10_000, KEPT - 2_000).len(), 1);
        assert_eq!(read(3_500, 400), []);
        assert_eq!(read(1_000, 500), [(1_000, 1_500)]);
    }
}

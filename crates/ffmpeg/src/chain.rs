//! Ogg files that hold several recordings, one after the other.
//!
//! The format allows to put complete files behind each other and calls the result chained. Recorders of radio stations write such
//! files, a recording for each title. FFmpeg plays them through as if they were one, and much goes wrong with that: it states the
//! length of the last one alone, timestamps begin anew with each of them, and a decoder does not learn that the later ones were
//! encoded in another way. So each recording is opened as the file that it is.

use std::{io, ops::Range, sync::Arc};

use drive_player_engine::{AudioReader, ByteSource, Length, MediaError, MediaInfo, PcmBlock};

use crate::{
    input::Input,
    ogg::{Page, Pages},
    reader::FfmpegReader,
};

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
    /// Those that were found so far, one behind the other from the beginning.
    links: Vec<Link>,
    /// The one that is being read, and the number of its next frame.
    turn: usize,
    reader: FfmpegReader,
    at: u64,
}

impl Chain {
    pub fn open(bytes: Arc<dyn ByteSource>, size: u64) -> Result<Self, MediaError> {
        let silent = || MediaError::Corrupt("there is no sound in it".into());
        let last = Pages::new(&*bytes, size).last()?.ok_or_else(silent)?;
        let (link, reader) = find(&bytes, size, last, 0)?.ok_or_else(silent)?;
        // Nobody has looked at the others yet.
        let info = MediaInfo { length: Length::Unknown, ..reader.info().clone() };
        Ok(Self { bytes, size, last, info, links: vec![link], turn: 0, reader, at: 0 })
    }

    /// Begins with another recording, which is one of those that are known or the next one after them. Says whether there is one.
    fn begin(&mut self, turn: usize) -> Result<bool, MediaError> {
        let reader = match self.links.get(turn) {
            Some(link) => open(&self.bytes, link.range.clone())?,
            None => {
                let end = self.links.last().map_or(0, |link| link.range.end);
                let Some((link, reader)) = find(&self.bytes, self.size, self.last, end)? else { return Ok(false) };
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

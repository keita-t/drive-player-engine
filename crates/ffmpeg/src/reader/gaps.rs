//! Where a media has nothing for some time.
//!
//! A recorder that was interrupted may write down nothing but the time at which it went on. So that the frames have the same numbers
//! however one gets to them, silence is heard for as long: after a seek it is the timestamps that tell them, and nobody can know
//! what was missing on the way.

use drive_player_engine::{Length, MediaError};
use ffmpeg_sys::AV_NOPTS_VALUE;

use super::FfmpegReader;
use crate::numbering::{Beginning, Run};

/// How many frames of silence are handed out at once.
pub(super) const SILENT_BLOCK: i64 = 4_096;

/// What is heard where a media has nothing, and only its timestamps tell that time went by.
pub(super) struct Silence {
    /// How many frames of it are left.
    pub frames: i64,
    /// The timestamp of the first one, if that is known.
    pub timestamp: i64,
}

impl FfmpegReader {
    /// Finds out where an Ogg file begins, the first block of which was taken for the frame `first`.
    ///
    /// A recording of a broadcast can begin anywhere in it, and its timestamps are those of the broadcast. But for Opus, FFmpeg does
    /// not notice, and takes what was before for a part of the media.
    pub(super) fn find_beginning(&mut self, first: i64) -> Result<(), MediaError> {
        let Some((end, packets)) = self.input.first_page() else { return Ok(()) };
        if self.input.is_chained() || self.info.codec == "opus" {
            return Ok(());
        }
        // Nothing comes out of the first packet of Vorbis.
        let blocks = packets - usize::from(self.info.codec == "vorbis");
        while self.following.len() < blocks && self.look_further()? {}
        let frames: i64 = self.following.iter().take(blocks).map(|(block, _)| self.frames(block)).sum();
        let before = self.numbering.frame_at(end).unwrap_or(0) - frames - first;
        if before >= self.noticeable() {
            self.numbering.begin_at(before);
            if let Length::Exact(length) = &mut self.info.length {
                *length = length.saturating_sub(before as u64);
            }
        }
        Ok(())
    }

    /// Lets so many frames of the silence go by.
    pub(super) fn fall_silent(&mut self, frames: i64) -> i64 {
        self.silent += frames;
        self.counted = self.counted.map(|first| first + frames);
        self.silence = self
            .silence
            .take()
            .map(|silence| Silence { frames: silence.frames - frames, timestamp: AV_NOPTS_VALUE })
            .filter(|silence| silence.frames > 0);
        frames
    }

    /// The silence before the block that follows, if its timestamp says that time went by since the one before.
    pub(super) fn silence_before_next(&mut self) -> Result<Option<Silence>, MediaError> {
        if self.input.is_chained() {
            // The timestamps of each recording begin anew.
            return Ok(None);
        }
        if self.input.is_ogg() {
            return self.silence_before_page();
        }
        let Some((_, timestamp)) = self.following.front() else { return Ok(None) };
        let (Some(stated), Some(end), Some(counted)) = (self.numbering.frame_at(*timestamp), self.end, self.counted)
        else {
            return Ok(None);
        };
        if !self.is_gap(stated - end) {
            return Ok(None);
        }

        // After a seek the number of this block is found from some that follow. It has to be the same one here.
        let (mut run, mut next, mut found) = (Run::default(), stated, Beginning::Unclear);
        for index in 0.. {
            if index == self.following.len() && !self.look_further()? {
                break;
            }
            let (block, timestamp) = &self.following[index];
            let (frames, timestamp) = (self.frames(block), *timestamp);
            let off = self.numbering.frame_at(timestamp).map_or(0, |stated| stated - next);
            if self.is_gap(-off) {
                // It was only one wrong timestamp.
                return Ok(None);
            }
            self.numbering.append(&mut run, timestamp, frames);
            next += off + frames;
            found = self.numbering.beginning(&run);
            if index > 0 && found != Beginning::Unclear {
                break;
            }
        }
        let first = match found {
            Beginning::At(first) if self.numbering.is_rounded() => first,
            _ => stated,
        };
        let is_within = match self.info.length {
            Length::Exact(length) => first < length as i64,
            Length::Estimated(length) => first < length as i64 + i64::from(self.info.sample_rate),
            Length::Unknown => true,
        };
        let frames = first - counted;
        if !is_within || !self.is_gap(frames) {
            return Ok(None);
        }
        Ok(Some(Silence { frames, timestamp: AV_NOPTS_VALUE }))
    }

    /// As [`silence_before_next`](Self::silence_before_next), for Ogg.
    ///
    /// A page states when it ends, and FFmpeg takes that for the time at which the next one begins. So that there was nothing for
    /// some time before a page is only seen from the next one, or from where the media ends.
    pub(super) fn silence_before_page(&mut self) -> Result<Option<Silence>, MediaError> {
        let Some(begin) = self.following.front().and_then(|(_, timestamp)| self.numbering.frame_at(*timestamp)) else {
            return Ok(None);
        };
        let Some((frames, end)) = self.page()? else { return Ok(None) };
        let silence = end - frames - begin;
        // Of the first page FFmpeg does not know when it begins, and says zero. There is nothing before that.
        let is_first = begin <= -self.noticeable();
        if !is_first && !self.is_gap(silence) {
            return Ok(None);
        }
        let first = &mut self.following[0].1;
        let timestamp = std::mem::replace(first, self.numbering.timestamp_of(begin + silence));
        Ok((!is_first).then_some(Silence { frames: silence, timestamp }))
    }

    /// How many frames there are in what follows on the same page of an Ogg file, and the number of the one after that.
    pub(super) fn page(&mut self) -> Result<Option<(i64, i64)>, MediaError> {
        let (mut frames, mut index) = (0, 0);
        while index < self.following.len() || self.look_further()? {
            let (block, timestamp) = &self.following[index];
            if index > 0
                && let Some(end) = self.numbering.frame_at(*timestamp)
            {
                return Ok(Some((frames, end)));
            }
            frames += self.frames(block);
            index += 1;
        }
        // The last one ends where the media does.
        Ok(match self.info.length {
            Length::Exact(length) if frames > 0 => Some((frames, length as i64)),
            _ => None,
        })
    }

    /// Whether so many frames between the end of a block and the beginning of the next one are a gap in the media. Timestamps of
    /// blocks that do follow each other are off by some milliseconds at most. And where more than an hour seems to be missing it is
    /// rather the timestamps that are wrong.
    pub(super) fn is_gap(&self, frames: i64) -> bool {
        (self.noticeable()..=3_600 * i64::from(self.info.sample_rate)).contains(&frames)
    }

    /// From how many frames on a difference is none of rounding.
    pub(super) fn noticeable(&self) -> i64 {
        i64::from(self.info.sample_rate) / 10
    }
}

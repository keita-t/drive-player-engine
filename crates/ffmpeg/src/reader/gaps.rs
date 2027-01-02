//! Where a media has nothing for some time.
//!
//! A recorder that was interrupted may write down nothing but the time at which it went on. So that the frames have the same numbers
//! however one gets to them, silence is heard for as long: after a seek it is the timestamps that tell them, and nobody can know
//! what was missing on the way.

use drive_player_engine::{Length, MediaError};

use super::FfmpegReader;
use crate::numbering::{Beginning, Run};

/// How many frames of silence are handed out at once.
pub(super) const SILENT_BLOCK: i64 = 4_096;

impl FfmpegReader {
    /// Lets up to `most` frames of the silence go by, and says how many these are.
    pub(super) fn fall_silent(&mut self, most: i64) -> i64 {
        let frames = most.min(self.silence);
        self.silence -= frames;
        self.silent += frames;
        self.counted = self.counted.map(|first| first + frames);
        frames
    }

    /// The silence before the block that follows, if its timestamp says that time went by since the one before.
    pub(super) fn silence_before_next(&mut self) -> Result<i64, MediaError> {
        let Some((_, timestamp)) = self.following.front() else { return Ok(0) };
        let (Some(stated), Some(end), Some(counted)) = (self.numbering.frame_at(*timestamp), self.end, self.counted)
        else {
            return Ok(0);
        };
        // Before the last page of an Ogg file it was already seen that there is one, which may look shorter than it is.
        let least = if self.after_gap == Some(stated) { 1 } else { self.noticeable() };
        let lengths = least..=self.longest_gap();
        if !lengths.contains(&(stated - end)) {
            return Ok(0);
        }

        // After a seek the number of this block is found from some that follow. It has to be the same one here.
        let (mut run, mut next, mut found) = (Run::default(), stated, Beginning::Unclear);
        for index in 0.. {
            if index == self.following.len() && !self.look_further()? {
                break;
            }
            let (block, timestamp) = &self.following[index];
            let (frames, timestamp) = (self.frames(block), *timestamp);
            let stated = self.numbering.frame_at(timestamp);
            let off = stated.map_or(0, |stated| stated - next);
            if self.is_gap(-off) {
                // It was only one wrong timestamp.
                return Ok(0);
            }
            self.numbering.append(&mut run, timestamp, frames);
            next += off + frames;
            found = self.numbering.beginning(&run);
            // That of the block alone could be wrong.
            if index > 0 && stated.is_some() && found != Beginning::Unclear {
                break;
            }
        }
        let first = match found {
            Beginning::At(first) if self.numbering.is_rounded() => first,
            _ => stated,
        };
        let frames = first - counted;
        Ok(if self.is_within(first) && lengths.contains(&frames) { frames } else { 0 })
    }

    /// Whether there can be sound at the frame `number`, by what the media says about its length.
    fn is_within(&self, number: i64) -> bool {
        match self.info.length {
            Length::Exact(length) => number < length as i64,
            Length::Estimated(length) => number < length as i64 + i64::from(self.info.sample_rate),
            Length::Unknown => true,
        }
    }

    /// Whether so many frames between the end of a block and the beginning of the next one are a gap in the media. Timestamps of
    /// blocks that do follow each other are off by some milliseconds at most.
    pub(super) fn is_gap(&self, frames: i64) -> bool {
        (self.noticeable()..=self.longest_gap()).contains(&frames)
    }

    /// How many frames a gap has at most. Where more than an hour seems to be missing it is rather the timestamps that are wrong.
    pub(super) fn longest_gap(&self) -> i64 {
        3_600 * i64::from(self.info.sample_rate)
    }

    /// From how many frames on a difference is none of rounding.
    pub(super) fn noticeable(&self) -> i64 {
        i64::from(self.info.sample_rate) / 10
    }
}

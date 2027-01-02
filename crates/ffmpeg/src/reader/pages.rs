//! When the sound of an Ogg file is.
//!
//! Its packets have no timestamps. A page states the time at which the last packet that ends on it ends, and from that [`Input`] counts
//! back. What that leaves open is found out here: where the file begins, and where its last page does.
//!
//! [`Input`]: crate::input::Input

use std::ops::Range;

use drive_player_engine::{Length, MediaError};
use ffmpeg_sys::AV_NOPTS_VALUE;

use super::FfmpegReader;
use crate::ogg::Page;

impl FfmpegReader {
    /// Sees to the timestamp of the last one of the blocks that follow: only the first one of a page has any. All others would say the
    /// same, and if it is wrong they all are.
    pub(super) fn date_newest(&mut self) -> Result<(), MediaError> {
        let (index, page) = (self.following.len() - 1, self.input.page());
        let Some(page) = page.filter(|page| self.page != Some(page.at)) else {
            self.following[index].1 = AV_NOPTS_VALUE;
            return Ok(());
        };
        self.page = Some(page.at);
        let begin = match self.numbering.frame_at(self.following[index].1) {
            None if page.ends_stream => {
                self.decode_rest()?;
                self.date_last_page(index, page)
            }
            begin => begin,
        };
        let (_, later) = self.first_page.filter(|(place, _)| *place == page.at).unwrap_or_default();
        // All of it can have been padding.
        if let Some((_, timestamp)) = self.following.get_mut(index) {
            *timestamp = begin.map_or(AV_NOPTS_VALUE, |begin| self.numbering.timestamp_of(begin + later));
        }
        Ok(())
    }

    /// Decodes the rest of a page.
    fn decode_rest(&mut self) -> Result<(), MediaError> {
        while self.input.is_within_page() {
            let mut block = std::mem::take(&mut self.spare);
            if self.decode_block(&mut block)?.is_none() {
                break;
            }
            self.following.push_back((block, AV_NOPTS_VALUE));
        }
        Ok(())
    }

    /// Finds out when the last page begins, if it can. The first block of it is the one at `index`. What goes on for longer than the page
    /// says was only put there by the encoder. It is dropped as soon as it is known where the file begins.
    fn date_last_page(&mut self, index: usize, page: Page) -> Option<i64> {
        let end = self.numbering.frame_at(self.input.end_of_page(page)?)?;
        let frames = self.frames_in(index..self.following.len());
        let last = self.frames_in(self.following.len() - 1..self.following.len());
        let is_first = index == 0 && self.counted == Some(self.beginning);
        // How much padding there usually is, and how much there can be. An encoder fills up the last packet with it. Only Opus allows for
        // more than that, and for a file without any sound. FLAC has no need for it, and if it ends earlier all the same, that is seen
        // from the length as elsewhere.
        let (usual, most) = match &*self.info.codec {
            "flac" => (0, 0),
            "opus" => (last, frames),
            _ => (last, last.min(frames - i64::from(is_first))),
        };

        // That is if nothing of it is padding.
        let begin = end - frames;
        let expected = self.ends_before(index);
        let padding = |expected: &i64| expected - begin;
        // Or there is a gap. It looks shorter than it is, by as much padding as there is. The very first page can begin anywhere.
        let least = match usual {
            _ if is_first => 1,
            0 => self.noticeable(),
            _ => self.noticeable() / 4 + 1,
        };
        let is_after_gap = |expected: &i64| begin - expected >= least;

        let likely = expected.iter().copied().find(|expected| (0..=usual).contains(&padding(expected)));
        let possible = || expected.iter().copied().filter(|expected| (0..=most).contains(&padding(expected))).min();
        // As long as it is not known where the file begins, that is the first one of these that goes together with this page.
        let after_gap = || expected.iter().copied().find(is_after_gap).filter(|_| !self.supposed.is_empty());
        let nearest = || expected.iter().copied().min_by_key(|expected| padding(expected).abs());
        let expected = likely.or_else(possible).or_else(after_gap).or_else(nearest)?;
        if is_after_gap(&expected) {
            self.after_gap = Some(begin);
            return Some(begin);
        }
        if (1..=most).contains(&(expected - begin)) && self.supposed.is_empty() {
            self.drop_last(expected - begin);
        }
        Some(expected)
    }

    /// Where the blocks before the one at `index` may end, the most likely place first.
    fn ends_before(&self, index: usize) -> Vec<i64> {
        if !self.supposed.is_empty() {
            let before = self.frames_in(0..index);
            return self.supposed.iter().map(|first| first + before).collect();
        }
        // By counting, and by the timestamps before. Each of them could be wrong.
        let counted = self.counted.map(|counted| counted + self.frames_in(0..index));
        let stated = self.following.range(..index).fold(self.end, |end, (block, timestamp)| {
            self.numbering.frame_at(*timestamp).or(end).map(|first| first + self.frames(block))
        });
        counted.into_iter().chain(stated).collect()
    }

    fn frames_in(&self, blocks: Range<usize>) -> i64 {
        self.following.range(blocks).map(|(block, _)| self.frames(block)).sum()
    }

    fn drop_last(&mut self, frames: i64) {
        let mut surplus = frames as usize * self.info.speakers.len();
        while let Some((block, _)) = self.following.back_mut().filter(|_| surplus > 0) {
            let dropped = surplus.min(block.samples.len());
            block.samples.truncate(block.samples.len() - dropped);
            surplus -= dropped;
            if block.samples.is_empty() {
                self.following.pop_back();
            }
        }
    }

    /// Finds out where the file begins, which has been taken for zero so far.
    ///
    /// A recording of a broadcast can begin anywhere in it, and its times are those of the broadcast. And if there is more on the first
    /// page than its time, what is too much comes first and is not to be heard.
    pub(super) fn find_beginning(&mut self) -> Result<(), MediaError> {
        let usual = self.beginning;
        self.supposed = vec![usual];
        // The first block may be there already.
        if !self.following.is_empty() {
            self.date_newest()?;
        } else if !self.look_further()? {
            return Ok(());
        }
        let (page, said) = (self.page, self.input.page());
        let first = self.numbering.frame_at(self.following[0].1).unwrap_or(usual);
        // What is too much on a page that is also the last one comes last.
        let is_last = said.is_some_and(|page| page.ends_stream);
        if first != usual && !(is_last && first < usual) {
            // No page with sound ends at zero, though some programs write that. And that of Opus does not begin before it.
            let end = said.and_then(|page| self.input.end_of_page(page)).unwrap_or(0);
            let is_valid = if self.info.codec == "opus" { first > usual } else { end > 0 };
            let begin = self.confirm_beginning(is_valid.then_some(first))?;
            self.begin_at(begin);
            let later = self.numbering.frame_at(self.following[0].1).map_or(0, |first| self.beginning - first);
            self.first_page = page.map(|page| (page, later));
            self.following[0].1 = self.numbering.timestamp_of(self.beginning);
        }
        self.supposed.clear();

        // Only now it is certain how much of the last page is heard, if that is among these. Each of them has a timestamp on its first
        // block.
        let index = self.following.iter().rposition(|(_, timestamp)| *timestamp != AV_NOPTS_VALUE);
        let page = self.input.page().filter(|page| page.ends_stream);
        if let (Some(index), Some(page)) = (index, page)
            && let Some(begin) = self.date_last_page(index, page)
            && let Some((_, timestamp)) = self.following.get_mut(index)
        {
            *timestamp = self.numbering.timestamp_of(begin);
        }
        Ok(())
    }

    /// Has the first block begin at the frame `first`, or at zero if that is later, which is then where the media begins. The sound of Opus
    /// always does, whatever its times begin with.
    fn begin_at(&mut self, first: i64) {
        let before = first - self.beginning;
        if before > 0 || self.info.codec == "opus" {
            self.numbering.begin_at(before);
            if let Length::Exact(length) = &mut self.info.length {
                *length = length.saturating_add_signed(-before);
            }
        } else {
            self.beginning = first;
        }
        (self.counted, self.end) = (Some(self.beginning), Some(self.beginning));
    }

    /// Where the file begins if by its first page that is the frame `first`, and not the usual one, or if that page does not tell. It is
    /// so if that goes together with what the next two say. Otherwise one of them is wrong.
    fn confirm_beginning(&mut self, first: Option<i64>) -> Result<i64, MediaError> {
        let usual = self.beginning;
        self.supposed = first.into_iter().chain([usual]).collect();
        let (mut others, mut frames, mut index) = (Vec::new(), 0, 0);
        while others.len() < 2 && (index < self.following.len() || self.look_further()?) {
            let (block, timestamp) = &self.following[index];
            if let Some(begin) = self.numbering.frame_at(*timestamp).filter(|_| index > 0) {
                // What a gap before the last page is at least longer than it looks.
                let hidden = if self.after_gap == Some(begin) { self.noticeable() * 3 / 4 } else { 0 };
                others.push(begin - frames + hidden);
                self.supposed.insert(self.supposed.len() - 1, begin - frames);
            }
            (frames, index) = (frames + self.frames(block), index + 1);
        }

        let goes_on = |first: &i64, later: &i64| first == later || self.is_gap(later - first);
        // Times that were written down from rounded ones are off by a little.
        let is_near = |first: i64, other: i64| (other - first).abs() < self.noticeable();
        Ok(match (first, &others[..]) {
            (Some(first), others)
                if [first].iter().chain(others).is_sorted_by(|first, later| goes_on(first, later)) =>
            {
                first
            }
            (_, []) => usual,
            (_, [second, third]) if second == third => *second,
            (_, [second, ..]) if first != Some(*second) && is_near(usual, *second) => usual,
            (Some(first), others) if others.iter().any(|later| goes_on(&first, later) || is_near(first, *later)) => {
                first
            }
            (_, [second, ..]) => *second,
        })
    }
}

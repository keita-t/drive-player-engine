//! When the sound of an Ogg file is.
//!
//! Its packets have no timestamps. A page states the time at which the last packet that ends on it ends, and from that [`Input`] counts
//! back. What that leaves open is found out here: where the file begins, and where its last page does.
//!
//! [`Input`]: crate::input::Input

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
            None if page.ends_stream => self.decode_last_page(index, page)?,
            begin => begin,
        };
        let (_, later) = self.first_page.filter(|(place, _)| *place == page.at).unwrap_or_default();
        self.following[index].1 = begin.map_or(AV_NOPTS_VALUE, |begin| self.numbering.timestamp_of(begin + later));
        Ok(())
    }

    /// Decodes the rest of the last page, and finds out when that begins, if it can. The first block of it is the one at `index`. What
    /// goes on for longer than the page says was only put there by the encoder, and is dropped.
    fn decode_last_page(&mut self, index: usize, page: Page) -> Result<Option<i64>, MediaError> {
        while self.input.is_within_page() {
            let mut block = std::mem::take(&mut self.spare);
            if self.decode_block(&mut block)?.is_none() {
                break;
            }
            self.following.push_back((block, AV_NOPTS_VALUE));
        }
        let Some(end) = self.input.end_of_page(page).and_then(|end| self.numbering.frame_at(end)) else {
            return Ok(None);
        };
        let frames: i64 = self.following.range(index..).map(|(block, _)| self.frames(block)).sum();
        // It goes on from the page before, by the timestamps or by counting, of which each could be wrong.
        let (mut stated, mut counted) = (self.end, self.counted);
        for (block, timestamp) in self.following.range(..index) {
            let frames = self.frames(block);
            stated = self.numbering.frame_at(*timestamp).or(stated).map(|first| first + frames);
            counted = counted.map(|first| first + frames);
        }
        let expected = [stated, counted].into_iter().flatten().min_by_key(|expected| (expected - (end - frames)).abs());
        let Some(expected) = expected else { return Ok(None) };
        // Or there is a gap before it.
        let begin = if end - frames - expected >= self.noticeable() { end - frames } else { expected };
        if end > begin {
            self.drop_last(begin + frames - end);
        }
        Ok(Some(begin))
    }

    fn drop_last(&mut self, frames: i64) {
        let mut surplus = frames.max(0) as usize * self.info.speakers.len();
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
        // The first block may be there already.
        if !self.following.is_empty() {
            self.date_newest()?;
        } else if !self.look_further()? {
            return Ok(());
        }
        let (usual, page) = (self.beginning, self.page);
        let Some(first) = self.numbering.frame_at(self.following[0].1).filter(|first| *first != usual) else {
            return Ok(());
        };
        self.beginning = self.confirm_beginning(first, usual)?;
        let before = self.beginning - usual;
        if before > 0 {
            self.numbering.begin_at(before);
            self.beginning = usual;
            if let Length::Exact(length) = &mut self.info.length {
                *length = length.saturating_sub(before as u64);
            }
        }
        (self.counted, self.end) = (Some(self.beginning), Some(self.beginning));
        let later = self.numbering.frame_at(self.following[0].1).map_or(0, |first| self.beginning - first);
        self.first_page = page.map(|page| (page, later));
        self.following[0].1 = self.numbering.timestamp_of(self.beginning);
        Ok(())
    }

    /// Where the file begins if by its first page that is the frame `first`, and not the `usual` one. That page alone may be wrong, so
    /// that the next two are asked as well.
    fn confirm_beginning(&mut self, first: i64, usual: i64) -> Result<i64, MediaError> {
        let (mut others, mut frames, mut index) = (Vec::new(), 0, 0);
        while others.len() < 2 && (index < self.following.len() || self.look_further()?) {
            let (block, timestamp) = &self.following[index];
            let begin = self.numbering.frame_at(*timestamp).map(|begin| begin - frames);
            others.extend(begin.filter(|_| index > 0));
            (frames, index) = (frames + self.frames(block), index + 1);
        }
        Ok(match others[..] {
            [] => first,
            _ if others.contains(&first) => first,
            [second, ..] if second == usual => usual,
            // There may be a gap behind the first page, or only that one is wrong.
            [second] => self.without_gap(first, second),
            [second, third, ..] if second == third => self.without_gap(first, second),
            _ => usual,
        })
    }

    /// The first one of two frames where there can be a gap between them, and otherwise the second one.
    fn without_gap(&self, first: i64, second: i64) -> i64 {
        if self.is_gap(second - first) { first } else { second }
    }
}

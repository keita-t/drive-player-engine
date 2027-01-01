//! Where in the media decoded frames belong.
//!
//! A media is the samples that follow each other. Its timestamps are notes about them, some of which are rounded (Matroska
//! keeps milliseconds) and some wrong. So a timestamp is asked only where there is nothing to count from: at the beginning
//! and after a seek. From there on frames are counted, and where a media is damaged what can be read follows what was.

use ffmpeg_sys::{AV_NOPTS_VALUE, AVRational, av_rescale_q};

/// Counts the frames of a stream.
pub(crate) struct Numbering {
    /// The timestamp of frame 0.
    origin: i64,
    timestamps: AVRational,
    frames: AVRational,
    /// The number the next frame will get, unless it is still to be asked for.
    next: Option<i64>,
}

impl Numbering {
    pub fn new(origin: i64, timestamps: AVRational, sample_rate: u32) -> Self {
        let frames = AVRational { num: 1, den: sample_rate as i32 };
        Self { origin, timestamps, frames, next: None }
    }

    /// How many frames a span of the stream's time holds.
    pub fn frames_in(&self, span: i64) -> u64 {
        // SAFETY: plain arithmetic on valid fractions.
        unsafe { av_rescale_q(span, self.timestamps, self.frames) }.max(0) as u64
    }

    /// The timestamp of a frame, which may be one before the first.
    pub fn timestamp_of(&self, frame: i64) -> i64 {
        // SAFETY: as above.
        self.origin.saturating_add(unsafe { av_rescale_q(frame, self.frames, self.timestamps) })
    }

    /// The number of the first of `count` decoded frames that were given `timestamp`. It is negative for what an encoder
    /// puts in front of the first frame.
    pub fn number(&mut self, timestamp: i64, count: u64) -> i64 {
        let stated = || match timestamp {
            AV_NOPTS_VALUE => 0,
            // SAFETY: as above.
            _ => unsafe { av_rescale_q(timestamp.saturating_sub(self.origin), self.timestamps, self.frames) },
        };
        let number = self.next.unwrap_or_else(stated);
        self.next = Some(number + count as i64);
        number
    }

    /// The next frame does not follow the last one: after a seek.
    pub fn lose_count(&mut self) {
        self.next = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MILLISECONDS: AVRational = AVRational { num: 1, den: 1_000 };
    const SAMPLES: AVRational = AVRational { num: 1, den: 44_100 };

    #[test]
    fn rounded_timestamps_do_not_break_the_count() {
        let mut numbering = Numbering::new(0, MILLISECONDS, 44_100);
        for block in 0..500 {
            let rounded = (block * 1_024 * 1_000 + 22_050) / 44_100;
            assert_eq!(numbering.number(rounded, 1_024), block * 1_024);
        }
    }

    #[test]
    fn frames_count_from_the_origin() {
        let mut numbering = Numbering::new(1_105, SAMPLES, 44_100);
        assert_eq!(numbering.number(1_105, 47), 0);
        assert_eq!(numbering.number(1_152, 1_152), 47);
        assert_eq!(numbering.timestamp_of(47), 1_152);
        assert_eq!(numbering.timestamp_of(-1_105), 0);
        numbering.lose_count();
        assert_eq!(numbering.number(0, 1_152), -1_105, "the encoder's delay comes before the first frame");
    }

    #[test]
    fn a_timestamp_that_contradicts_the_count_is_not_believed() {
        let mut numbering = Numbering::new(0, SAMPLES, 44_100);
        assert_eq!(numbering.number(0, 1_000), 0);
        assert_eq!(numbering.number(5_000, 1_000), 1_000);
        assert_eq!(numbering.number(0, 1_000), 2_000);
        assert_eq!(numbering.number(AV_NOPTS_VALUE, 1_000), 3_000);
    }

    #[test]
    fn after_a_seek_the_timestamp_decides() {
        let mut numbering = Numbering::new(0, SAMPLES, 44_100);
        numbering.number(0, 1_000);
        numbering.lose_count();
        assert_eq!(numbering.number(90_000, 1_000), 90_000);
        assert_eq!(numbering.number(91_000, 1_000), 91_000);
    }
}

//! Giving every decoded frame its number.
//!
//! A media is the samples that follow each other, and its timestamps are notes about them, some of which are rounded
//! (Matroska keeps milliseconds) and some wrong. So frames are numbered by counting. A timestamp is believed where there
//! is nothing to count from, and where it is ahead of the count by more than its own coarseness: then something is missing,
//! and the frames after the gap keep their place. One that falls behind the count is not believed. Believing it would mean
//! that the same sound comes twice, and throw away what may well be new.

use ffmpeg_sys::{AV_NOPTS_VALUE, AVRational, av_rescale_q};

/// How long a gap may be, in seconds, before the clock is taken to have jumped.
const FORWARD: i64 = 60;

/// Counts the frames of a stream, with its timestamps as a guide.
pub(crate) struct Numbering {
    /// The timestamp of frame 0.
    origin: i64,
    timestamps: AVRational,
    frames: AVRational,
    /// How far a timestamp may be from the count by rounding alone, in frames.
    tolerance: i64,
    /// Added to what the timestamps say, once their clock has jumped.
    shift: i64,
    /// The number the next frame will get if nothing is missing.
    next: Option<i64>,
}

impl Numbering {
    pub fn new(origin: i64, timestamps: AVRational, sample_rate: u32) -> Self {
        let frames = AVRational { num: 1, den: sample_rate as i32 };
        // SAFETY: plain arithmetic on valid fractions.
        let tolerance = unsafe { av_rescale_q(1, timestamps, frames) } + 1;
        Self { origin, timestamps, frames, tolerance, shift: 0, next: None }
    }

    /// How many frames a span of the stream's time holds.
    pub fn frames_in(&self, span: i64) -> u64 {
        // SAFETY: as above.
        unsafe { av_rescale_q(span, self.timestamps, self.frames) }.max(0) as u64
    }

    /// The timestamp of a frame, which may be one before the first.
    pub fn timestamp_of(&self, frame: i64) -> i64 {
        // SAFETY: as above.
        self.origin.saturating_add(unsafe { av_rescale_q(frame - self.shift, self.frames, self.timestamps) })
    }

    /// The number of the first of `count` decoded frames that were given `timestamp`. It is negative for what an encoder
    /// puts in front of the first frame.
    pub fn number(&mut self, timestamp: i64, count: u64) -> i64 {
        let stated = (timestamp != AV_NOPTS_VALUE).then(|| {
            // SAFETY: as above.
            unsafe { av_rescale_q(timestamp.saturating_sub(self.origin), self.timestamps, self.frames) + self.shift }
        });
        let number = match (stated, self.next) {
            (None, next) => next.unwrap_or(0),
            (Some(stated), None) => stated,
            (Some(stated), Some(next)) => match stated - next {
                off if off.abs() <= self.tolerance => next,
                gap if gap > 0 && gap <= FORWARD * i64::from(self.frames.den) => stated,
                jump => {
                    self.shift -= jump;
                    next
                }
            },
        };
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
    fn a_gap_moves_what_follows_it() {
        let mut numbering = Numbering::new(0, SAMPLES, 44_100);
        assert_eq!(numbering.number(0, 1_000), 0);
        assert_eq!(numbering.number(5_000, 1_000), 5_000);
        assert_eq!(numbering.number(AV_NOPTS_VALUE, 1_000), 6_000);
        assert_eq!(numbering.number(7_000, 1_000), 7_000);
    }

    #[test]
    fn a_clock_that_starts_over_is_not_followed() {
        let mut numbering = Numbering::new(0, SAMPLES, 44_100);
        numbering.number(0, 441_000);
        assert_eq!(numbering.number(0, 1_000), 441_000);
        assert_eq!(numbering.number(1_000, 1_000), 442_000);
        assert_eq!(numbering.number(1 << 40, 1_000), 443_000);

        // However little there was before.
        let mut numbering = Numbering::new(0, SAMPLES, 44_100);
        numbering.number(0, 5_000);
        assert_eq!(numbering.number(0, 1_000), 5_000);
        assert_eq!(numbering.number(1_000, 1_000), 6_000);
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

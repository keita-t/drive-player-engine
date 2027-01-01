//! Where in the media a timestamp is.
//!
//! A media is the samples that follow each other. Its timestamps are notes about them, some of which are rounded (Matroska
//! keeps milliseconds) and some wrong. So frames are counted, and a timestamp is asked only where there is nothing to count
//! from: at the beginning and after a seek. Where a media is damaged, what can be read follows what was.
//!
//! Where timestamps are rounded so much that they fall between the frames, the decoder's blocks say the rest. They follow
//! each other in steps that are longer than a timestamp is off, so that only one of them can have begun there.

use ffmpeg_sys::{AV_NOPTS_VALUE, AVRational, av_rescale_q};

/// Converts between the timestamps of a stream and the numbers of its frames.
#[derive(Clone, Copy)]
pub(crate) struct Numbering {
    /// The timestamp of frame 0.
    origin: i64,
    timestamps: AVRational,
    frames: AVRational,
    blocks: Option<Blocks>,
}

/// Where a decoder's blocks can begin: at the frame `one` and any number of `step`s before and after it.
#[derive(Clone, Copy)]
struct Blocks {
    one: i64,
    step: i64,
}

impl Numbering {
    pub fn new(origin: i64, timestamps: AVRational, sample_rate: u32) -> Self {
        Self { origin, timestamps, frames: AVRational { num: 1, den: sample_rate as i32 }, blocks: None }
    }

    /// Whether there are frames whose time no timestamp can state.
    pub fn is_rounded(&self) -> bool {
        let (unit, second) = (i64::from(self.timestamps.num), i64::from(self.timestamps.den));
        second % (unit * i64::from(self.frames.den)) != 0
    }

    /// From now on timestamps are those of blocks, of which one begins at the frame `one`, and all others a number of `step`s
    /// away from it.
    pub fn count_in_blocks(&mut self, one: i64, step: i64) {
        self.blocks = (step > 0).then_some(Blocks { one, step });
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

    /// The frame at `timestamp`, if that says anything. It is negative for what an encoder puts in front of the first frame.
    pub fn frame_at(&self, timestamp: i64) -> Option<i64> {
        if timestamp == AV_NOPTS_VALUE {
            return None;
        }
        // SAFETY: as above.
        let stated = unsafe { av_rescale_q(timestamp.saturating_sub(self.origin), self.timestamps, self.frames) };
        Some(self.blocks.map_or(stated, |blocks| blocks.nearest(stated, self.rounding())))
    }

    /// By how many frames a rounded timestamp can be off: by its unit if it was cut off, and by half of that again for the
    /// encoder's delay, which is taken off it and rounded as well.
    fn rounding(&self) -> i64 {
        // SAFETY: as above.
        unsafe { av_rescale_q(3, self.timestamps, AVRational { num: 2, den: self.frames.den }) }
    }
}

impl Blocks {
    /// The beginning of a block nearest to `frame`, if it is within `reach`. Otherwise the media is not as regular as it
    /// seemed, and `frame` is as good a guess as any.
    fn nearest(self, frame: i64, reach: i64) -> i64 {
        let nearest = self.one + (frame - self.one + self.step / 2).div_euclid(self.step) * self.step;
        if (nearest - frame).abs() <= reach { nearest } else { frame }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLES: AVRational = AVRational { num: 1, den: 44_100 };

    #[test]
    fn frames_count_from_the_origin() {
        let numbering = Numbering::new(1_105, SAMPLES, 44_100);
        assert_eq!(numbering.frame_at(1_105), Some(0));
        assert_eq!(numbering.frame_at(1_152), Some(47));
        assert_eq!(numbering.frame_at(0), Some(-1_105), "the encoder's delay comes before the first frame");
        assert_eq!(numbering.frame_at(AV_NOPTS_VALUE), None);
        assert_eq!((numbering.timestamp_of(47), numbering.timestamp_of(-1_105)), (1_152, 0));
    }

    #[test]
    fn a_span_of_time_is_a_number_of_frames() {
        let numbering = Numbering::new(7, AVRational { num: 1, den: 1_000 }, 44_100);
        assert_eq!(numbering.frames_in(1_000), 44_100);
        assert_eq!(numbering.frames_in(-1), 0);
    }

    #[test]
    fn a_rounded_timestamp_means_the_block_that_begins_there() {
        const MILLISECONDS: AVRational = AVRational { num: 1, den: 1_000 };
        let mut numbering = Numbering::new(0, MILLISECONDS, 44_100);
        assert!(numbering.is_rounded());
        assert_eq!(numbering.frame_at(70), Some(3_087));
        // The first block lost the encoder's delay, and the second begins 47 frames into the media.
        numbering.count_in_blocks(47, 1_152);
        for block in 0..10_000 {
            let frame = 47 + 1_152 * block;
            let milliseconds = frame as f64 / 44.1;
            for timestamp in [milliseconds.floor(), milliseconds.round(), milliseconds.ceil()] {
                assert_eq!(numbering.frame_at(timestamp as i64), Some(frame));
            }
        }
        assert_eq!(numbering.frame_at(-25), Some(-1_105), "the encoder's delay comes before the first frame");
        assert_eq!(numbering.frame_at(13), Some(573), "no block begins anywhere near");
    }

    #[test]
    fn a_timestamp_that_can_name_every_frame_is_not_rounded() {
        for (num, den, sample_rate) in [(1, 44_100, 44_100), (1, 28_224_000, 44_100), (1, 96_000, 48_000)] {
            assert!(!Numbering::new(0, AVRational { num, den }, sample_rate).is_rounded());
        }
        // In Matroska the unit is a number of nanoseconds, which may be close to a frame and still is none.
        for (num, den, sample_rate) in [(1, 1_000, 48_000), (22_675, 1_000_000_000, 44_100), (1, 90_000, 44_100)] {
            assert!(Numbering::new(0, AVRational { num, den }, sample_rate).is_rounded());
        }
    }
}

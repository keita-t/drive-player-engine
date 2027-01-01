//! Where in the media a timestamp is.
//!
//! A media is the samples that follow each other. Its timestamps are notes about them, some of which are rounded (Matroska
//! keeps milliseconds) and some wrong. So frames are counted, and a timestamp is asked only where there is nothing to count
//! from: at the beginning and after a seek. Where a media is damaged, what can be read follows what was.

use ffmpeg_sys::{AV_NOPTS_VALUE, AVRational, av_rescale_q};

/// Converts between the timestamps of a stream and the numbers of its frames.
#[derive(Clone, Copy)]
pub(crate) struct Numbering {
    /// The timestamp of frame 0.
    origin: i64,
    timestamps: AVRational,
    frames: AVRational,
}

impl Numbering {
    pub fn new(origin: i64, timestamps: AVRational, sample_rate: u32) -> Self {
        Self { origin, timestamps, frames: AVRational { num: 1, den: sample_rate as i32 } }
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
        // SAFETY: as above.
        (timestamp != AV_NOPTS_VALUE)
            .then(|| unsafe { av_rescale_q(timestamp.saturating_sub(self.origin), self.timestamps, self.frames) })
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
}

//! Where in the media a timestamp is.
//!
//! A media is the samples that follow each other. Its timestamps are notes about them, some of which are rounded (Matroska
//! keeps milliseconds) and some wrong. So frames are counted, and a timestamp is asked only where there is nothing to count
//! from: at the beginning and after a seek. Where a media is damaged, what can be read follows what was.
//!
//! A timestamp that is rounded to more than a frame does not say which one it means, and short blocks can even share one. But
//! all timestamps of a media are rounded in the same way, and so none is off by a whole unit more than another. How far those
//! of the first blocks are off is known, as the blocks can be counted. Further on, a run of blocks has to begin at the one
//! frame that leaves its timestamps off by no more than theirs.

use ffmpeg_sys::{AV_NOPTS_VALUE, AVRational, av_rescale_q};

/// Converts between the timestamps of a stream and the numbers of its frames.
#[derive(Clone, Copy)]
pub(crate) struct Numbering {
    /// The timestamp of frame 0.
    origin: i64,
    timestamps: AVRational,
    frames: AVRational,
    /// Where timestamps are rounded.
    blocks: Option<Blocks>,
}

/// What the first blocks of a media say about the others.
#[derive(Clone, Copy)]
struct Blocks {
    /// The timestamp of the first one.
    first: i64,
    /// The frame at which the second one begins. All others begin a number of `step`s before or after it.
    second: i64,
    step: i64,
    /// Those of their timestamps, as far as they are known.
    offsets: Option<Offsets>,
}

/// By how much timestamps are after the frames they belong to, from the least to the most. It is measured in parts of a
/// second, of which both a frame and a unit of the timestamps are a whole number.
#[derive(Clone, Copy)]
struct Offsets {
    least: i128,
    most: i128,
}

impl Offsets {
    fn and(self, other: Self) -> Self {
        Self { least: self.least.min(other.least), most: self.most.max(other.most) }
    }

    fn moved(self, by: i128) -> Self {
        Self { least: self.least + by, most: self.most + by }
    }

    fn width(self) -> i128 {
        self.most - self.least
    }
}

/// Blocks that follow each other.
#[derive(Clone, Copy, Default)]
pub(crate) struct Run {
    /// How many frames there are in them.
    pub frames: i64,
    /// Those of their timestamps if the first block began at frame 0.
    offsets: Option<Offsets>,
}

/// What is known about the frame a [`Run`] begins at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Beginning {
    At(i64),
    /// More blocks will tell.
    Unclear,
    /// The timestamps do not tell.
    Unknown,
}

impl Numbering {
    pub fn new(origin: i64, timestamps: AVRational, sample_rate: u32) -> Self {
        Self { origin, timestamps, frames: AVRational { num: 1, den: sample_rate as i32 }, blocks: None }
    }

    /// How long a unit of the timestamps is, as [`Offsets`] are measured.
    fn unit(&self) -> i128 {
        i128::from(self.timestamps.num) * i128::from(self.frames.den)
    }

    /// How long a frame is, as [`Offsets`] are measured.
    fn frame(&self) -> i128 {
        i128::from(self.timestamps.den)
    }

    /// Whether a timestamp can mean more than one frame.
    pub fn is_rounded(&self) -> bool {
        let (unit, frame) = (self.unit(), self.frame());
        // For HE-AAC, MP4 often counts at half the rate. Its blocks are all of an even length, so that nothing is lost.
        2 * unit > frame && frame % unit != 0 && unit != 2 * frame
    }

    /// Adds a block of `frames` with a `timestamp`, if it has one, to the end of `run`.
    pub fn append(&self, run: &mut Run, timestamp: i64, frames: i64) {
        if timestamp != AV_NOPTS_VALUE {
            let time = i128::from(timestamp) - i128::from(self.origin);
            let offset = time * self.unit() - i128::from(run.frames) * self.frame();
            let offsets = Offsets { least: offset, most: offset };
            run.offsets = Some(run.offsets.map_or(offsets, |others| others.and(offsets)));
        }
        run.frames += frames;
    }

    /// Sets out to learn how timestamps are rounded. The first block has the timestamp `first`, and the second one begins at the
    /// frame `second`.
    pub fn begin_learning(&mut self, first: i64, second: i64) {
        self.blocks = Some(Blocks { first, second, step: 1, offsets: None });
    }

    /// Learns from `run`, which begins with the second block, and that blocks begin a number of `step`s from each other. Says
    /// whether that is enough to tell where any other run begins, if that is as long.
    pub fn learn(&mut self, run: &Run, step: i64) -> bool {
        let (unit, frame) = (self.unit(), self.frame());
        let Some(blocks) = &mut self.blocks else { return true };
        blocks.step = step;
        blocks.offsets = run.offsets.map(|offsets| offsets.moved(-i128::from(blocks.second) * frame));
        blocks.offsets.is_some_and(|offsets| offsets.width() >= unit - i128::from(step) * frame / 2)
    }

    /// Where `run` begins.
    pub fn beginning(&self, run: &Run) -> Beginning {
        let Some(offsets) = run.offsets else { return Beginning::Unclear };
        let frame = self.frame();
        let Some(Blocks { second, step, offsets: known, .. }) = self.blocks else {
            return Beginning::At(divide(offsets.least, frame) as i64);
        };
        let Some(known) = known.filter(|_| run.frames <= self.enough()) else { return Beginning::Unknown };
        let (second, step) = (i128::from(second) * frame, i128::from(step) * frame);
        // How much all offsets differ if `run` begins that many steps after the second block.
        let width = |steps: i128| known.and(offsets.moved(-second - steps * step)).width();
        // Not every media keeps to that. Where blocks are long, there is no harm in a little more.
        let fits = |steps| width(steps) < self.unit().max(step / 2);
        let nearest = divide(offsets.least + offsets.most - known.least - known.most - 2 * second, 2 * step);
        match (fits(nearest - 1), fits(nearest), fits(nearest + 1)) {
            (false, true, false) => Beginning::At(((second + nearest * step) / frame) as i64),
            (_, true, _) => Beginning::Unclear,
            _ => Beginning::Unknown,
        }
    }

    /// Where the first block that was decoded after going to the beginning begins, if it has that `timestamp` and so many
    /// `frames`. `None` if that is not the first one of all, or if the timestamp is not rounded and tells as well.
    pub fn beginning_of_first(&self, timestamp: i64, frames: i64) -> Option<i64> {
        self.blocks.filter(|blocks| blocks.first == timestamp).map(|blocks| blocks.second - frames)
    }

    /// How many frames are enough to show all ways in which the timestamps of blocks of the same length can be rounded, at the
    /// usual rates and with units of up to a millisecond.
    pub fn enough(&self) -> i64 {
        2 * i64::from(self.frames.den)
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

/// `a / b`, rounded to the nearest whole number.
fn divide(a: i128, b: i128) -> i128 {
    (2 * a + b).div_euclid(2 * b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLES: AVRational = AVRational { num: 1, den: 44_100 };
    const MILLISECONDS: AVRational = AVRational { num: 1, den: 1_000 };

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
        let numbering = Numbering::new(7, MILLISECONDS, 44_100);
        assert_eq!(numbering.frames_in(1_000), 44_100);
        assert_eq!(numbering.frames_in(-1), 0);
    }

    #[test]
    fn one_timestamp_is_enough_where_it_names_a_frame() {
        let numbering = Numbering::new(1_105, SAMPLES, 44_100);
        let mut run = Run::default();
        numbering.append(&mut run, AV_NOPTS_VALUE, 100);
        assert_eq!(numbering.beginning(&run), Beginning::Unclear);
        numbering.append(&mut run, 2_305, 100);
        assert_eq!(numbering.beginning(&run), Beginning::At(1_100), "counted back from the second block");
    }

    #[test]
    fn only_a_timestamp_that_can_mean_several_frames_is_rounded() {
        for (num, den, rate) in [
            (1, 44_100, 44_100),
            (1, 28_224_000, 44_100),
            (1, 96_000, 48_000),
            (1, 90_000, 44_100),
            (1, 24_000, 48_000),
        ] {
            assert!(!Numbering::new(0, AVRational { num, den }, rate).is_rounded(), "{num}/{den} at {rate}");
        }
        // In Matroska the unit is a number of nanoseconds, which may be close to a frame and still is none.
        for (num, den, rate) in [(1, 1_000, 48_000), (22_675, 1_000_000_000, 44_100), (1, 1_000, 8_000)] {
            assert!(Numbering::new(0, AVRational { num, den }, rate).is_rounded(), "{num}/{den} at {rate}");
        }
    }

    /// Every way to round, every length of a block up to some, and every place to begin: the frame is the right one, or there
    /// is none.
    #[test]
    fn a_run_of_rounded_timestamps_begins_at_one_frame_only() {
        for rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
            for step in [16, 32, 40, 64, 80, 100, 576, 1_024, 4_096] {
                for rounding in [0.0, 0.3, 0.5, 0.999] {
                    // The first block may be a shorter one, and the timestamps may begin anywhere.
                    let timestamp = |frame: i64| (frame as f64 * 1_000.0 / f64::from(rate) + rounding).floor() as i64;
                    let mut numbering = Numbering::new(7, MILLISECONDS, rate);
                    let (second, mut run) = (step / 4, Run::default());
                    numbering.begin_learning(0, second);
                    while run.frames <= numbering.enough() {
                        let next = second + run.frames;
                        numbering.append(&mut run, timestamp(next), step);
                        if numbering.learn(&run, step) {
                            break;
                        }
                    }
                    for block in (0..3_000).step_by(7) {
                        let (begin, mut run) = (second + block * step, Run::default());
                        let found = loop {
                            let next = begin + run.frames;
                            numbering.append(&mut run, timestamp(next), step);
                            match numbering.beginning(&run) {
                                Beginning::Unclear => {}
                                found => break found,
                            }
                        };
                        let case = format!("blocks of {step} at {rate} Hz, rounded by {rounding}, from {begin}");
                        assert_eq!(found, Beginning::At(begin), "{case}");
                    }
                }
            }
        }
    }

    /// Some programs note when a block came in, and not where it belongs.
    #[test]
    fn long_blocks_are_told_from_each_other_even_by_bad_timestamps() {
        let mut numbering = Numbering::new(0, MILLISECONDS, 48_000);
        let mut run = Run::default();
        numbering.append(&mut run, 22, 960);
        numbering.begin_learning(0, 960);
        assert!(numbering.learn(&run, 960));
        for late in [0, 3, 7] {
            let mut run = Run::default();
            numbering.append(&mut run, 20 * 51 + late, 960);
            assert_eq!(numbering.beginning(&run), Beginning::At(960 * 51), "{late} ms late");
        }
    }

    #[test]
    fn timestamps_that_follow_no_rule_tell_nothing() {
        let mut numbering = Numbering::new(0, MILLISECONDS, 48_000);
        let mut run = Run::default();
        numbering.begin_learning(0, 64);
        assert!(!numbering.learn(&run, 64), "there was no timestamp");
        numbering.append(&mut run, 1, 64);
        assert_eq!(numbering.beginning(&run), Beginning::Unknown);
        assert_eq!(numbering.beginning_of_first(0, 40), Some(24));
        assert_eq!(numbering.beginning_of_first(1, 40), None, "it is another block");

        let mut first = Run::default();
        for timestamp in [1, 3, 4] {
            numbering.append(&mut first, timestamp, 64);
        }
        assert!(numbering.learn(&first, 64));
        let mut run = Run::default();
        for timestamp in [1_000, 1_003] {
            numbering.append(&mut run, timestamp, 64);
        }
        assert_eq!(numbering.beginning(&run), Beginning::Unknown, "two blocks are not three milliseconds apart");
    }
}

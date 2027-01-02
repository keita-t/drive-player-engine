//! Where in the media a timestamp is.
//!
//! A media is the samples that follow each other. Its timestamps are notes about them, some of which are rounded (Matroska
//! keeps milliseconds) and some wrong. So frames are counted, and a timestamp is asked only where there is nothing to count
//! from: at the beginning, after a seek, and where time went by without any sound.
//!
//! A timestamp that is rounded to more than a frame does not say which one it means, and short blocks can even share one. But
//! all timestamps of a media are rounded in the same way, and so none is off by a whole unit more than another. How far those
//! of the first blocks are off is known, as the blocks can be counted. Further on, a run of blocks has to begin at the one
//! frame that leaves its timestamps off by no more than theirs. If there is none, blocks do not follow each other as they did
//! at first, as where two files were put together, and the frames have to be counted from the beginning.
//!
//! Nothing tells a run from another one that would have the very same timestamps. So blocks that are less than a unit from
//! where they would be can be taken for those.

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
    /// What the timestamps are rounded to, as [`Offsets`] are measured.
    unit: i128,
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
        self.blocks = Some(Blocks { first, second, step: 1, unit: self.unit(), offsets: None });
    }

    /// Learns from `run`, which begins with the second block, and that blocks begin a number of `step`s from each other. Says
    /// whether more blocks would not tell more.
    pub fn learn(&mut self, run: &Run, step: i64) -> bool {
        let (unit, frame) = (self.unit(), self.frame());
        // mkvmerge writes down in smaller units what it has read in milliseconds, which are then what counts.
        let milliseconds = unit.max(frame * i128::from(self.frames.den) / 1_000);
        let (Some(blocks), Some(offsets)) = (&mut self.blocks, run.offsets) else { return false };
        blocks.step = step;
        blocks.unit = if offsets.width() < unit { unit } else { milliseconds };
        blocks.offsets = Some(offsets.moved(-i128::from(blocks.second) * frame));
        show_all(offsets, i128::from(step) * frame, milliseconds)
    }

    /// Where `run` begins.
    pub fn beginning(&self, run: &Run) -> Beginning {
        let Some(offsets) = run.offsets else { return Beginning::Unclear };
        let frame = self.frame();
        let Some(Blocks { second, step, unit, offsets: known, .. }) = self.blocks else {
            return Beginning::At(divide(offsets.least, frame) as i64);
        };
        let Some(known) = known else { return Beginning::Unknown };
        let (second, step) = (i128::from(second) * frame, i128::from(step) * frame);
        // Whether timestamps were all rounded in the same way if `run` begins that many steps after the second block.
        let fits = |steps: i128| known.and(offsets.moved(-second - steps * step)).width() < unit;
        let nearest = divide(offsets.least + offsets.most - known.least - known.most - 2 * second, 2 * step);
        let is_enough = run.frames >= self.enough();
        match (fits(nearest - 1), fits(nearest), fits(nearest + 1)) {
            (_, false, _) => Beginning::Unknown,
            (false, _, false) if is_enough || show_all(offsets, step, unit) => {
                Beginning::At(((second + nearest * step) / frame) as i64)
            }
            _ if is_enough => Beginning::Unknown,
            _ => Beginning::Unclear,
        }
    }

    /// Where the first block that was decoded after going to the beginning begins, if it has that `timestamp` and so many
    /// `frames`. `None` if that is not the first one of all, or if the timestamp is not rounded and tells as well.
    pub fn beginning_of_first(&self, timestamp: i64, frames: i64) -> Option<i64> {
        self.blocks.filter(|blocks| blocks.first == timestamp).map(|blocks| blocks.second - frames)
    }

    /// How many frames are enough to look at, if the timestamps do not show all there is before.
    pub fn enough(&self) -> i64 {
        2 * i64::from(self.frames.den)
    }

    /// Has what was the frame `first` be frame 0.
    pub fn begin_at(&mut self, first: i64) {
        self.origin = self.timestamp_of(first);
    }

    /// The time of frame 0, in seconds.
    pub fn start(&self) -> f64 {
        self.origin as f64 * f64::from(self.timestamps.num) / f64::from(self.timestamps.den)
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

/// Whether `offsets` are about as far apart as they can be for blocks that begin `step` after each other, with timestamps that
/// are rounded to a `unit`.
fn show_all(offsets: Offsets, step: i128, unit: i128) -> bool {
    // The offsets of such blocks are this far from each other. For some lengths that is so little that it would take forever to
    // see all of them.
    let gap = greatest_common_divisor(step, unit).max(unit / 8);
    offsets.width() >= unit - gap
}

fn greatest_common_divisor(a: i128, b: i128) -> i128 {
    if b == 0 { a } else { greatest_common_divisor(b, a % b) }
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

    /// What [`Numbering`] makes of a media with these `timestamps`, whose blocks all have `step` frames but for the last ones.
    fn learned(rate: u32, unit: AVRational, step: i64, timestamp: impl Fn(i64) -> i64) -> Numbering {
        let mut numbering = Numbering::new(0, unit, rate);
        numbering.begin_learning(timestamp(0), step);
        let mut run = Run::default();
        while run.frames < numbering.enough() && !numbering.learn(&run, step) {
            let next = step + run.frames;
            numbering.append(&mut run, timestamp(next), step);
        }
        numbering
    }

    fn found(numbering: &Numbering, step: i64, timestamps: impl IntoIterator<Item = i64>) -> Beginning {
        let mut run = Run::default();
        for timestamp in timestamps {
            numbering.append(&mut run, timestamp, step);
            match numbering.beginning(&run) {
                Beginning::Unclear => {}
                found => return found,
            }
        }
        Beginning::Unclear
    }

    /// As where two files were put together, the first of which ended within a block.
    #[test]
    fn blocks_that_were_moved_are_not_taken_for_others() {
        let timestamp = |frame: i64| (frame + 24) / 48;
        for step in [256, 1_024, 4_096] {
            let numbering = learned(48_000, MILLISECONDS, step, timestamp);
            let from = |begin: i64| (0..200).map(move |block| timestamp(begin + block * step));
            assert_eq!(found(&numbering, step, from(70 * step)), Beginning::At(70 * step));
            for moved in [16, 48, 100, step / 2, step - 128, step - 16] {
                let begin = 70 * step + moved;
                assert_eq!(found(&numbering, step, from(begin)), Beginning::Unknown, "{step}, moved by {moved}");
            }
        }
    }

    #[test]
    fn timestamps_that_were_milliseconds_before_are_recognized() {
        const NANOSECONDS: AVRational = AVRational { num: 10_415, den: 1_000_000_000 };
        let milliseconds = |frame: i64| (frame + 48) / 96;
        let finer = |frame: i64| (milliseconds(frame) * 1_000_000 + 5_207) / 10_415;
        let exact = |frame: i64| (frame * 1_000_000_000 / 96_000 + 5_207) / 10_415;
        for (timestamp, noticed) in [(&finer as &dyn Fn(i64) -> i64, 40), (&exact, 2)] {
            let numbering = learned(96_000, NANOSECONDS, 4_096, timestamp);
            let from = |begin: i64| (0..40).map(move |block| timestamp(begin + block * 4_096));
            assert_eq!(found(&numbering, 4_096, from(409_600)), Beginning::At(409_600));
            assert_eq!(found(&numbering, 4_096, from(409_600 + noticed)), Beginning::Unknown);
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

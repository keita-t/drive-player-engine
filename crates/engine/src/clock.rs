//! When the frames of the tape are heard.

use std::{
    ops::Range,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use crate::time::{duration_to_frames, duration_to_frames_up, frames_to_duration};

/// **The line between frame numbers and real time**, drawn by the output's callback and read by everyone else.
///
/// While sound comes out without interruption, one frame and the time it is heard at say the time of every other. The
/// callback names such a frame with each run it takes. Nothing is added up and nothing drifts: however long a stream
/// runs, its latest run alone decides.
pub(crate) struct HeardClock {
    rate: u32,
    line: Mutex<Line>,
}

#[derive(Default)]
struct Line {
    /// The latest run, and when it begins to be heard. Unknown between the output's stopping and its next run.
    run: Option<(Range<u64>, Instant)>,
    gaps: Gaps,
    /// When the output was done for. Nothing is heard from then on, whatever it has taken, and nothing it still says counts.
    end: Option<Instant>,
}

/// An interruption: the frames before `frame` are heard `length` frames earlier than the line through the frames after it
/// says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Gap {
    frame: u64,
    length: u64,
}

/// **The latest interruptions**, the last one first. The output takes sound ahead of time, so the listener may not have come
/// to any of them yet.
///
/// There is room for a fixed number, since the output's callback must not allocate. If more of them than that are still to be
/// heard, the first ones are taken for a single long one: the sound between those is counted when it is over and not as it
/// is heard. Everything before and after them keeps its exact time, and at no moment more counts as heard than was.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Gaps([Gap; 32]);

impl Gaps {
    /// Before the frame `frame` there are `length` frames of silence.
    pub fn add(&mut self, frame: u64, length: u64) {
        let [.., second, first] = &mut self.0;
        if first.length > 0 {
            *second = Gap { frame: first.frame, length: first.length + second.length };
        }
        self.0.rotate_right(1);
        self.0[0] = Gap { frame, length };
    }
}

/// What a listener hears at some time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hearing {
    /// How many frames have been heard.
    pub frames: u64,
    /// Whether the next one is being heard, and not silence.
    pub is_sound: bool,
}

impl HeardClock {
    pub fn new(rate: u32) -> Self {
        Self { rate, line: Mutex::default() }
    }

    /// The output has taken the frames `run`, and nothing after them yet. They are heard from `at` on, and before them there
    /// were `gaps`. For the output's callback, which may not wait: if someone is reading the line at this moment, the next run
    /// will do.
    pub fn record(&self, run: Range<u64>, at: Instant, gaps: &Gaps) {
        if let Ok(mut line) = self.line.try_lock()
            && line.end.is_none()
        {
            line.run = Some((run, at));
            line.gaps = *gaps;
        }
    }

    /// Forgets when frames are heard. For when the output has stopped: time goes on, and the frames do not.
    pub fn forget(&self) {
        let mut line = self.lock();
        if line.end.is_none() {
            line.run = None;
        }
    }

    /// The output is done for since `at`, unless it was before that already. What the clock says is settled by this.
    pub fn end(&self, at: Instant) {
        self.lock().end.get_or_insert(at);
    }

    /// What is heard at `now`, as far as is known.
    pub fn hearing(&self, now: Instant) -> Option<Hearing> {
        let line = self.lock();
        let (Range { start: frame, end: until }, at) = line.run.clone()?;
        let has_ended = line.end.is_some_and(|end| end <= now);
        let now = line.end.map_or(now, |end| end.min(now));
        // Negative where the line, drawn on behind a gap, comes out before the first frame.
        let mut heard = match now.checked_duration_since(at) {
            Some(since) => frame as i64 + duration_to_frames(since, self.rate) as i64,
            None => frame as i64 - duration_to_frames_up(at - now, self.rate) as i64,
        };
        let mut is_silence = false;
        for gap in line.gaps.0 {
            let (frame, length) = (gap.frame as i64, gap.length as i64);
            if heard >= frame {
                break;
            }
            heard += length;
            if heard >= frame {
                (heard, is_silence) = (frame, true);
                break;
            }
        }
        let frames = (heard.max(0) as u64).min(until);
        Some(Hearing { frames, is_sound: heard >= 0 && frames < until && !is_silence && !has_ended })
    }

    /// When the first `frames` frames will have been heard.
    pub fn time_of(&self, frames: u64) -> Option<Instant> {
        let line = self.lock();
        let (Range { start: frame, .. }, at) = line.run.clone()?;
        let skipped: u64 = line.gaps.0.iter().filter(|gap| frames <= gap.frame).map(|gap| gap.length).sum();
        match frames.checked_sub(frame + skipped) {
            Some(ahead) => at.checked_add(frames_to_duration(ahead, self.rate)),
            // Rounded, like the other, to the side on which the last of them has been heard whole.
            None => {
                let behind = frames_to_duration(frame + skipped - frames, self.rate);
                at.checked_sub(behind).map(|at| at + Duration::from_nanos(1))
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Line> {
        self.line.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// **Where on the tape the listener is**: the number of frames that have been heard.
///
/// It only ever goes forward. A device's timestamps waver by a few milliseconds, and a position that followed them would
/// jump back now and then; here it stands still until it is overtaken.
pub(crate) struct PlayHead {
    heard: u64,
    moving: bool,
    /// Whether it goes on from there as time does: the next frame is being heard.
    sounding: bool,
}

impl PlayHead {
    pub fn new() -> Self {
        Self { heard: 0, moving: false, sounding: false }
    }

    /// The head at `now`.
    pub fn advance(&mut self, clock: &HeardClock, now: Instant) -> u64 {
        let hearing = clock.hearing(now).filter(|_| self.moving);
        if let Some(Hearing { frames, .. }) = hearing {
            self.heard = self.heard.max(frames);
        }
        // Where it waits for the clock it stands still.
        self.sounding = hearing.is_some_and(|hearing| hearing.is_sound && hearing.frames == self.heard);
        self.heard
    }

    /// Where the head was when it was last advanced.
    pub fn heard(&self) -> u64 {
        self.heard
    }

    /// Whether a frame from `frame` on was being heard then, so that the head goes on as time does.
    pub fn is_sounding_from(&self, frame: u64) -> bool {
        self.sounding && self.heard >= frame
    }

    /// Lets the head follow the clock, or holds it where it is.
    pub fn set_moving(&mut self, moving: bool) {
        self.moving = moving;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// Further than any test comes.
    const FAR: u64 = 1 << 50;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// A clock, and a time well after it was made.
    fn clock() -> (HeardClock, Instant) {
        (HeardClock::new(RATE), Instant::now() + ms(1_000))
    }

    impl HeardClock {
        /// How many frames have been heard by `now`.
        fn heard_by(&self, now: Instant) -> Option<u64> {
            self.hearing(now).map(|hearing| hearing.frames)
        }
    }

    fn no_gaps() -> Gaps {
        Gaps::default()
    }

    fn gap(frame: u64, length: u64) -> Gaps {
        let mut gaps = no_gaps();
        gaps.add(frame, length);
        gaps
    }

    #[test]
    fn frames_are_heard_when_the_output_says_and_evenly_from_there() {
        let (clock, start) = clock();
        assert_eq!(clock.heard_by(start), None);
        clock.record(960..FAR, start, &no_gaps());
        assert_eq!(clock.heard_by(start), Some(960));
        assert_eq!(clock.heard_by(start + ms(10)), Some(1_440));
        assert_eq!(clock.heard_by(start - ms(10)), Some(480));
        assert_eq!(clock.heard_by(start - ms(500)), Some(0), "nothing was heard before the beginning");
        assert_eq!(clock.time_of(1_920), Some(start + ms(20)));
        assert_eq!(clock.time_of(480), Some(start - ms(10) + Duration::from_nanos(1)));
    }

    #[test]
    fn at_the_time_of_a_frame_it_has_been_heard() {
        let clock = HeardClock::new(44_100);
        let start = Instant::now() + ms(1_000);
        clock.record(10_007..FAR, start, &no_gaps());
        for frames in [9_000, 10_006, 10_007, 10_008, 33_333] {
            assert!(clock.heard_by(clock.time_of(frames).unwrap()).unwrap() >= frames);
        }
    }

    #[test]
    fn before_a_gap_everything_is_heard_earlier() {
        let (clock, start) = clock();
        // 20 ms of sound, 10 ms of silence, and sound again, all taken before any of it is heard.
        clock.record(0..FAR, start, &no_gaps());
        clock.record(960..FAR, start + ms(30), &gap(960, 480));
        clock.record(1_440..FAR, start + ms(40), &gap(960, 480));
        let hearing = |ms_after| clock.hearing(start + ms(ms_after)).unwrap();
        assert_eq!(hearing(15), Hearing { frames: 720, is_sound: true });
        assert_eq!(hearing(25), Hearing { frames: 960, is_sound: false });
        assert_eq!(hearing(35), Hearing { frames: 1_200, is_sound: true });
        assert_eq!(clock.time_of(480), Some(start + ms(10) + Duration::from_nanos(1)));
        assert_eq!(clock.time_of(960), Some(start + ms(20) + Duration::from_nanos(1)), "before the silence");
        assert_eq!(clock.time_of(1_440), Some(start + ms(40)));
    }

    #[test]
    fn nothing_is_heard_before_the_first_frame_nor_after_the_output_broke() {
        let (clock, start) = clock();
        clock.record(0..FAR, start + ms(20), &no_gaps());
        assert_eq!(clock.hearing(start + ms(10)), Some(Hearing { frames: 0, is_sound: false }));
        assert_eq!(clock.hearing(start + ms(30)), Some(Hearing { frames: 480, is_sound: true }));
        clock.end(start + ms(40));
        clock.end(start + ms(70));
        assert_eq!(clock.hearing(start + ms(30)), Some(Hearing { frames: 480, is_sound: true }));
        assert_eq!(clock.hearing(start + ms(90)), Some(Hearing { frames: 960, is_sound: false }));
    }

    #[test]
    fn a_gap_longer_than_the_sound_before_it_does_not_move_that() {
        let (clock, start) = clock();
        // 10 ms of sound, 40 ms of silence, and sound again.
        clock.record(0..FAR, start, &no_gaps());
        clock.record(480..FAR, start + ms(50), &gap(480, 1_920));
        assert_eq!(clock.heard_by(start - ms(5)), Some(0));
        assert_eq!(clock.heard_by(start + ms(5)), Some(240));
        assert_eq!(clock.heard_by(start + ms(20)), Some(480), "during the silence");
        assert_eq!(clock.heard_by(start + ms(55)), Some(720));
    }

    #[test]
    fn the_head_never_goes_back_nor_past_what_the_output_has_taken() {
        let (clock, start) = clock();
        let mut head = PlayHead::new();
        head.set_moving(true);
        assert_eq!(head.advance(&clock, start), 0);
        clock.record(0..960, start, &no_gaps());
        assert_eq!(head.advance(&clock, start + ms(15)), 720);
        // The next run is announced 5 ms later than the one before promised.
        clock.record(960..1_920, start + ms(25), &no_gaps());
        assert_eq!(head.advance(&clock, start + ms(16)), 720);
        assert_eq!(head.advance(&clock, start + ms(25)), 960);
        assert_eq!(head.advance(&clock, start + ms(900)), 1_920);
    }

    #[test]
    fn what_a_broken_output_says_afterwards_changes_nothing() {
        let (clock, start) = clock();
        clock.record(0..960, start, &no_gaps());
        clock.end(start + ms(15));
        // A callback that was under way still tells of its run, and someone stops the stream for good.
        clock.record(960..1_920, start + ms(17), &no_gaps());
        assert_eq!(clock.heard_by(start + ms(30)), Some(720));
        clock.forget();
        assert_eq!(clock.heard_by(start + ms(30)), Some(720));
    }

    #[test]
    fn a_head_that_waits_for_the_clock_does_not_advance() {
        let (clock, start) = clock();
        let mut head = PlayHead::new();
        head.set_moving(true);
        clock.record(0..960, start, &no_gaps());
        let mut look = |ms_after| {
            let heard = head.advance(&clock, start + ms(ms_after));
            (heard, head.is_sounding_from(0))
        };
        assert_eq!(look(15), (720, true));
        // The next run is announced 5 ms later than the one before promised.
        clock.record(960..9_600, start + ms(25), &no_gaps());
        assert_eq!(look(16), (720, false));
        assert_eq!(look(20), (720, true), "it is where the clock is again");
        assert_eq!(look(21), (768, true));
    }

    #[test]
    fn sound_is_being_heard_from_its_first_frame_to_its_last() {
        let (clock, start) = clock();
        let mut head = PlayHead::new();
        head.set_moving(true);
        // The output takes a run that begins anew at frame 4800, which is heard 100 ms later.
        clock.record(4_800..9_600, start + ms(100), &no_gaps());
        let mut sounds_at = |ms_after| {
            head.advance(&clock, start + ms(ms_after));
            head.is_sounding_from(4_800)
        };
        assert_eq!([0, 99, 100, 199, 200].map(&mut sounds_at), [false, false, true, true, false]);
        head.set_moving(false);
        head.advance(&clock, start + ms(150));
        assert!(!head.is_sounding_from(4_800));
    }

    #[test]
    fn a_held_head_stays_while_time_goes_on() {
        let (clock, start) = clock();
        let mut head = PlayHead::new();
        head.set_moving(true);
        clock.record(0..4_800, start, &no_gaps());
        head.advance(&clock, start + ms(10));
        head.set_moving(false);
        assert_eq!(head.advance(&clock, start + ms(80)), 480);
        clock.forget();
        head.set_moving(true);
        assert_eq!(head.advance(&clock, start + ms(5_000)), 480, "it waits for the output to start again");
        clock.record(4_800..9_600, start + ms(5_090), &no_gaps());
        assert_eq!(head.advance(&clock, start + ms(5_010)), 960);
    }

    #[test]
    fn the_line_holds_after_days() {
        let clock = HeardClock::new(44_100);
        let start = Instant::now();
        let frames = 44_100 * 86_400 * 30 + 17;
        clock.record(frames..FAR, start, &no_gaps());
        assert_eq!(clock.heard_by(start + ms(1_000)), Some(frames + 44_100));
    }
}

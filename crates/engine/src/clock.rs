//! When the frames of the tape are heard.

use std::{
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
    /// This many frames have been heard at this time. Unknown between the output's stopping and its next run.
    anchor: Option<(u64, Instant)>,
    gap: Gap,
}

/// An interruption the listener may not have come to yet, since the output takes sound ahead of time: the frames before
/// `frame` are heard `length` frames earlier than the line through the frames after it says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Gap {
    pub frame: u64,
    pub length: u64,
}

impl HeardClock {
    pub fn new(rate: u32) -> Self {
        Self { rate, line: Mutex::default() }
    }

    /// The frames from `frame` on are heard from `at` on, after `gap` if there was one. For the output's callback, which
    /// may not wait: `false` if someone was reading the line, and it has to be said again with the next run.
    pub fn record(&self, frame: u64, at: Instant, gap: Option<Gap>) -> bool {
        let Ok(mut line) = self.line.try_lock() else { return false };
        line.anchor = Some((frame, at));
        line.gap = gap.unwrap_or(line.gap);
        true
    }

    /// Whether a run has been recorded since the output was started.
    pub fn is_running(&self) -> bool {
        self.lock().anchor.is_some()
    }

    /// Forgets when frames are heard. For when the output has stopped: time goes on, and the frames do not.
    pub fn forget(&self) {
        self.lock().anchor = None;
    }

    /// How many frames have been heard by `now`, if the tape is long enough.
    pub fn heard_by(&self, now: Instant) -> Option<u64> {
        let line = self.lock();
        let (frame, at) = line.anchor?;
        // Negative where the line, drawn on behind a gap, comes out before the first frame.
        let heard = match now.checked_duration_since(at) {
            Some(since) => frame as i64 + duration_to_frames(since, self.rate) as i64,
            None => frame as i64 - duration_to_frames_up(at - now, self.rate) as i64,
        };
        let gap = (line.gap.frame as i64, line.gap.length as i64);
        let heard = if heard >= gap.0 { heard } else { (heard + gap.1).min(gap.0) };
        Some(heard.max(0) as u64)
    }

    /// When the first `frames` frames will have been heard.
    pub fn time_of(&self, frames: u64) -> Option<Instant> {
        let line = self.lock();
        let (frame, at) = line.anchor?;
        // For a frame before a gap this is late by the gap, and whoever waits for it looks again then.
        if frames >= frame {
            at.checked_add(frames_to_duration(frames - frame, self.rate))
        } else {
            // Rounded, like the other, to the side on which the last of them has been heard whole.
            at.checked_sub(frames_to_duration(frame - frames, self.rate)).map(|at| at + Duration::from_nanos(1))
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
}

impl PlayHead {
    pub fn new() -> Self {
        Self { heard: 0, moving: false }
    }

    /// The head at `now`, on a tape the output has taken up to `claimed`.
    pub fn advance(&mut self, clock: &HeardClock, claimed: u64, now: Instant) -> u64 {
        if self.moving
            && let Some(heard) = clock.heard_by(now)
        {
            self.heard = self.heard.max(heard.min(claimed));
        }
        self.heard
    }

    /// Where the head was when it was last advanced.
    pub fn heard(&self) -> u64 {
        self.heard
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

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// A clock, and a time well after it was made.
    fn clock() -> (HeardClock, Instant) {
        (HeardClock::new(RATE), Instant::now() + ms(1_000))
    }

    #[test]
    fn frames_are_heard_when_the_output_says_and_evenly_from_there() {
        let (clock, start) = clock();
        assert_eq!(clock.heard_by(start), None);
        clock.record(960, start, None);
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
        clock.record(10_007, start, None);
        for frames in [9_000, 10_006, 10_007, 10_008, 33_333] {
            assert!(clock.heard_by(clock.time_of(frames).unwrap()).unwrap() >= frames);
        }
    }

    #[test]
    fn before_a_gap_everything_is_heard_earlier() {
        let (clock, start) = clock();
        // 20 ms of sound, 10 ms of silence, and sound again, all taken before any of it is heard.
        clock.record(0, start, None);
        clock.record(960, start + ms(30), Some(Gap { frame: 960, length: 480 }));
        clock.record(1_440, start + ms(40), None);
        assert_eq!(clock.heard_by(start + ms(15)), Some(720));
        assert_eq!(clock.heard_by(start + ms(25)), Some(960), "during the silence");
        assert_eq!(clock.heard_by(start + ms(35)), Some(1_200));
    }

    #[test]
    fn a_gap_longer_than_the_sound_before_it_does_not_move_that() {
        let (clock, start) = clock();
        // 10 ms of sound, 40 ms of silence, and sound again.
        clock.record(0, start, None);
        clock.record(480, start + ms(50), Some(Gap { frame: 480, length: 1_920 }));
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
        assert_eq!(head.advance(&clock, 0, start), 0);
        clock.record(0, start, None);
        assert_eq!(head.advance(&clock, 960, start + ms(15)), 720);
        // The next run is announced 5 ms later than the one before promised.
        clock.record(960, start + ms(25), None);
        assert_eq!(head.advance(&clock, 1_920, start + ms(16)), 720);
        assert_eq!(head.advance(&clock, 1_920, start + ms(25)), 960);
        assert_eq!(head.advance(&clock, 1_920, start + ms(900)), 1_920);
    }

    #[test]
    fn a_held_head_stays_while_time_goes_on() {
        let (clock, start) = clock();
        let mut head = PlayHead::new();
        head.set_moving(true);
        clock.record(0, start, None);
        head.advance(&clock, 4_800, start + ms(10));
        head.set_moving(false);
        assert_eq!(head.advance(&clock, 4_800, start + ms(80)), 480);
        clock.forget();
        head.set_moving(true);
        assert_eq!(head.advance(&clock, 4_800, start + ms(5_000)), 480, "it waits for the output to start again");
        clock.record(4_800, start + ms(5_090), None);
        assert_eq!(head.advance(&clock, 9_600, start + ms(5_010)), 960);
    }

    #[test]
    fn the_line_holds_after_days() {
        let clock = HeardClock::new(44_100);
        let start = Instant::now();
        let frames = 44_100 * 86_400 * 30 + 17;
        clock.record(frames, start, None);
        assert_eq!(clock.heard_by(start + ms(1_000)), Some(frames + 44_100));
    }
}

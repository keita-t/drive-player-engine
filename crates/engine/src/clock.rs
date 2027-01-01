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
///
/// Where the sound is interrupted the line is not right for what comes before: it says too little until the interruption has
/// passed, or, if nobody could be told of that yet, too much. Either is no more than what the output takes ahead of time, and
/// afterwards the line is exact again.
pub(crate) struct HeardClock {
    rate: u32,
    /// This many frames have been heard at this time. Unknown between the output's stopping and its next run.
    anchor: Mutex<Option<(u64, Instant)>>,
}

impl HeardClock {
    pub fn new(rate: u32) -> Self {
        Self { rate, anchor: Mutex::default() }
    }

    /// The frames from `frame` on are heard from `at` on. For the output's callback, which may not wait: if someone is
    /// reading the line at this moment, the next run will do.
    pub fn record(&self, frame: u64, at: Instant) {
        if let Ok(mut anchor) = self.anchor.try_lock() {
            *anchor = Some((frame, at));
        }
    }

    /// Forgets when frames are heard. For when the output has stopped: time goes on, and the frames do not.
    pub fn forget(&self) {
        *self.lock() = None;
    }

    /// How many frames have been heard by `now`, if the tape is long enough. Negative before the first.
    pub fn heard_by(&self, now: Instant) -> Option<i64> {
        let (frame, at) = (*self.lock())?;
        Some(match now.checked_duration_since(at) {
            Some(since) => frame as i64 + duration_to_frames(since, self.rate) as i64,
            None => frame as i64 - duration_to_frames_up(at - now, self.rate) as i64,
        })
    }

    /// When the first `frames` frames will have been heard.
    pub fn time_of(&self, frames: u64) -> Option<Instant> {
        let (frame, at) = (*self.lock())?;
        if frames >= frame {
            at.checked_add(frames_to_duration(frames - frame, self.rate))
        } else {
            // Rounded, like the other, to the side on which the last of them has been heard whole.
            at.checked_sub(frames_to_duration(frame - frames, self.rate)).map(|at| at + Duration::from_nanos(1))
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<(u64, Instant)>> {
        self.anchor.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// **Where on the tape the listener is**: the number of frames that have been heard.
///
/// It only ever goes forward. A device's timestamps waver by a few milliseconds, and a position that followed them would
/// jump back now and then; here it stands still until it is overtaken.
pub(crate) struct PlayHead {
    heard: u64,
    moving: bool,
    /// Whether it goes on from there as time does.
    advancing: bool,
}

impl PlayHead {
    pub fn new() -> Self {
        Self { heard: 0, moving: false, advancing: false }
    }

    /// The head at `now`, on a tape the output has taken up to `claimed`.
    pub fn advance(&mut self, clock: &HeardClock, claimed: u64, now: Instant) -> u64 {
        let by_the_clock = clock.heard_by(now).filter(|_| self.moving);
        if let Some(heard) = by_the_clock {
            self.heard = self.heard.max((heard.max(0) as u64).min(claimed));
        }
        // Where it waits for the clock, or for the output to take more, it stands still.
        self.advancing = by_the_clock == Some(self.heard as i64) && self.heard < claimed;
        self.heard
    }

    /// Where the head was when it was last advanced.
    pub fn heard(&self) -> u64 {
        self.heard
    }

    /// Whether it was going on as time does then, at `frame` or after it.
    pub fn is_advancing_from(&self, frame: u64) -> bool {
        self.advancing && self.heard >= frame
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
        clock.record(960, start);
        assert_eq!(clock.heard_by(start), Some(960));
        assert_eq!(clock.heard_by(start + ms(10)), Some(1_440));
        assert_eq!(clock.heard_by(start - ms(10)), Some(480));
        assert_eq!(clock.heard_by(start - ms(30)), Some(-480), "nothing is heard before the beginning");
        assert_eq!(clock.time_of(1_920), Some(start + ms(20)));
        assert_eq!(clock.time_of(480), Some(start - ms(10) + Duration::from_nanos(1)));
    }

    #[test]
    fn at_the_time_of_a_frame_it_has_been_heard() {
        let clock = HeardClock::new(44_100);
        let start = Instant::now() + ms(1_000);
        clock.record(10_007, start);
        for frames in [9_000, 10_006, 10_007, 10_008, 33_333] {
            assert!(clock.heard_by(clock.time_of(frames).unwrap()).unwrap() >= frames as i64);
        }
    }

    #[test]
    fn the_head_never_goes_back_nor_past_what_the_output_has_taken() {
        let (clock, start) = clock();
        let mut head = PlayHead::new();
        head.set_moving(true);
        assert_eq!(head.advance(&clock, 0, start), 0);
        clock.record(0, start);
        assert_eq!(head.advance(&clock, 960, start + ms(15)), 720);
        // The next run is announced 5 ms later than the one before promised.
        clock.record(960, start + ms(25));
        assert_eq!(head.advance(&clock, 1_920, start + ms(16)), 720);
        assert_eq!(head.advance(&clock, 1_920, start + ms(25)), 960);
        assert_eq!(head.advance(&clock, 1_920, start + ms(900)), 1_920);
    }

    #[test]
    fn a_head_that_waits_for_the_clock_does_not_advance() {
        let (clock, start) = clock();
        let mut head = PlayHead::new();
        head.set_moving(true);
        clock.record(0, start);
        let mut look = |ms_after| {
            let heard = head.advance(&clock, 9_600, start + ms(ms_after));
            (heard, head.is_advancing_from(0))
        };
        assert_eq!(look(15), (720, true));
        // The next run is announced 5 ms later than the one before promised.
        clock.record(960, start + ms(25));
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
        clock.record(4_800, start + ms(100));
        let mut sounds_at = |ms_after| {
            head.advance(&clock, 9_600, start + ms(ms_after));
            head.is_advancing_from(4_800)
        };
        assert_eq!([0, 99, 100, 199, 200].map(&mut sounds_at), [false, false, true, true, false]);
        head.set_moving(false);
        head.advance(&clock, 9_600, start + ms(150));
        assert!(!head.is_advancing_from(4_800));
    }

    #[test]
    fn a_held_head_stays_while_time_goes_on() {
        let (clock, start) = clock();
        let mut head = PlayHead::new();
        head.set_moving(true);
        clock.record(0, start);
        head.advance(&clock, 4_800, start + ms(10));
        head.set_moving(false);
        assert_eq!(head.advance(&clock, 4_800, start + ms(80)), 480);
        clock.forget();
        head.set_moving(true);
        assert_eq!(head.advance(&clock, 4_800, start + ms(5_000)), 480, "it waits for the output to start again");
        clock.record(4_800, start + ms(5_090));
        assert_eq!(head.advance(&clock, 9_600, start + ms(5_010)), 960);
    }

    #[test]
    fn the_line_holds_after_days() {
        let clock = HeardClock::new(44_100);
        let start = Instant::now();
        let frames = 44_100 * 86_400 * 30 + 17;
        clock.record(frames, start);
        assert_eq!(clock.heard_by(start + ms(1_000)), Some(frames as i64 + 44_100));
    }
}

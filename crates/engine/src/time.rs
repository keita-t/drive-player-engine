//! Conversion between counted frames and durations.
//!
//! Inside the engine a time is a number of frames at a known rate: an integer, which adds up without error however
//! long the media is. Durations exist only where the host sees them, or a clock.

use std::time::Duration;

const NANOS_PER_SECOND: u64 = 1_000_000_000;

/// How long `frames` last at `rate` frames per second.
///
/// Rounded up to the nanosecond, so that [`duration_to_frames`], which rounds down, gives the same frame back: a
/// position the engine reported seeks to the very frame it was reported for.
pub(crate) fn frames_to_duration(frames: u64, rate: u32) -> Duration {
    let rate = u64::from(rate);
    Duration::new(frames / rate, 0) + Duration::from_nanos((frames % rate * NANOS_PER_SECOND).div_ceil(rate))
}

/// How many whole frames at `rate` frames per second go into `time`.
pub(crate) fn duration_to_frames(time: Duration, rate: u32) -> u64 {
    whole_seconds(time, rate).saturating_add(u64::from(time.subsec_nanos()) * u64::from(rate) / NANOS_PER_SECOND)
}

/// How many frames at `rate` frames per second it takes to fill `time`.
pub(crate) fn duration_to_frames_up(time: Duration, rate: u32) -> u64 {
    let rest = (u64::from(time.subsec_nanos()) * u64::from(rate)).div_ceil(NANOS_PER_SECOND);
    whole_seconds(time, rate).saturating_add(rest)
}

fn whole_seconds(time: Duration, rate: u32) -> u64 {
    time.as_secs().saturating_mul(u64::from(rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_survives_the_way_through_a_duration() {
        for rate in [8_000, 11_025, 22_050, 44_100, 48_000, 88_200, 96_000, 192_000] {
            for frame in (0..3 * u64::from(rate)).step_by(7).chain([u64::from(rate) * 36_000 + 1]) {
                assert_eq!(
                    duration_to_frames(frames_to_duration(frame, rate), rate),
                    frame,
                    "frame {frame} at {rate} Hz"
                );
            }
        }
    }

    #[test]
    fn whole_seconds_are_exact() {
        assert_eq!(frames_to_duration(44_100 * 90, 44_100), Duration::from_secs(90));
        assert_eq!(duration_to_frames(Duration::from_millis(500), 44_100), 22_050);
        assert_eq!(duration_to_frames_up(Duration::from_millis(500), 44_100), 22_050);
    }

    #[test]
    fn a_part_of_a_frame_counts_as_none_or_as_one() {
        let time = Duration::from_nanos(30_000);
        assert_eq!((duration_to_frames(time, 48_000), duration_to_frames_up(time, 48_000)), (1, 2));
    }
}

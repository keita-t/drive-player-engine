//! What the engine promises, one promise at a time.

use super::*;

const SECOND: u64 = RATE as u64;

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

fn phase(phase: Phase) -> impl Fn(&mut Studio) -> bool {
    move |studio| studio.phase() == phase
}

/// Where each run of sound begins that does not go on from the frame before, by the media and frame it begins with.
fn beginnings(sound: &[Heard]) -> Vec<(u64, u64)> {
    let mut beginnings = Vec::new();
    let mut expected = None;
    for heard in sound {
        if let Heard::Frame(media, frame) = *heard {
            if expected != Some((media, frame)) {
                beginnings.push((media, frame));
            }
            expected = Some((media, frame + 1));
        }
    }
    beginnings
}

#[test]
fn items_follow_each_other_without_a_frame_between_them() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 2 * SECOND + 17).item(), true);
    studio.pass_time(ms(500));
    studio.set_next(first, TestMedia::new(2, SECOND + 5).item()).unwrap();
    studio.pass_until(phase(Phase::Ended));

    assert_eq!(studio.sound(), [frames(1, 0..2 * SECOND + 17), frames(2, 0..SECOND + 5)].concat());
    assert_eq!(studio.story(), ["opened 1", "started 1", "opened 2", "ended 1", "started 2", "ended 2"]);
}

#[test]
fn a_repeat_is_the_same_item_as_its_own_next() {
    let mut studio = Studio::new();
    let item = TestMedia::new(1, SECOND).item();
    let mut playing = studio.load(item.clone(), true);
    for _ in 0..3 {
        let next = studio.set_next(playing, item.clone()).unwrap();
        studio.pass_until(|studio| studio.snapshot().playing == Some(next));
        playing = next;
    }
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), frames(1, 0..SECOND).repeat(4));
}

#[test]
fn items_shorter_than_what_the_output_holds_are_played_one_by_one() {
    let mut studio = Studio::with_latency(ms(200));
    let mut playing = studio.load(TestMedia::new(1, 1_000).item(), true);
    for number in 2..8 {
        let next = studio.set_next(playing, TestMedia::new(number, 1_000).item()).unwrap();
        studio.pass_until(|studio| studio.snapshot().playing == Some(next));
        playing = next;
    }
    studio.pass_until(phase(Phase::Ended));
    let all = (1..8).flat_map(|number| frames(number, 0..1_000));
    assert_eq!(
        studio.sound().iter().copied().filter(|heard| *heard != Heard::Silence).collect::<Vec<_>>(),
        all.collect::<Vec<_>>()
    );
}

#[test]
fn the_position_is_the_frame_that_is_being_heard() {
    let mut studio = Studio::with_latency(ms(150));
    let first = studio.load(TestMedia::new(1, SECOND).item(), true);
    studio.set_next(first, TestMedia::new(2, 3 * SECOND).item()).unwrap();
    while studio.time() < ms(3_500) {
        studio.pass();
        let snapshot = studio.snapshot();
        match studio.heard.last().copied() {
            // With the last frame of an item heard, the one that follows is the current one.
            Some(Heard::Frame(1, frame)) if frame + 1 == SECOND => {
                assert_eq!((snapshot.playing.unwrap().get().get(), snapshot.position), (2, ms(0)));
            }
            Some(Heard::Frame(media, frame)) => {
                assert_eq!(snapshot.playing.unwrap().get().get(), media);
                assert_eq!(snapshot.position, Duration::from_secs(frame + 1) / RATE);
                assert!(snapshot.buffered > snapshot.position);
            }
            _ => {}
        }
    }
}

#[test]
fn a_seek_counts_at_once_and_nothing_old_is_heard_after_it() {
    let mut studio = Studio::with_latency(ms(150));
    let playing = studio.load(TestMedia::new(1, 10 * SECOND).item(), true);
    studio.pass_time(ms(1_000));
    let before = studio.heard.len();

    studio.seek(playing, ms(7_000)).unwrap();
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.position, snapshot.advancing), (ms(7_000), false));
    studio.pass_time(ms(500));

    let after: Vec<_> = studio.heard[before..].iter().copied().filter(|heard| *heard != Heard::Silence).collect();
    assert_eq!(after, frames(1, 7 * SECOND..7 * SECOND + after.len() as u64));
    assert!(after.len() > SECOND as usize / 4);
    assert_eq!(studio.story(), ["opened 1", "started 1"], "it is the same playing");
}

#[test]
fn a_seek_while_paused_is_shown_and_heard_later() {
    let mut studio = Studio::new();
    let playing = studio.load(TestMedia::new(1, 10 * SECOND).item(), true);
    studio.pass_time(ms(300));
    studio.pause();
    studio.pass_time(ms(300));
    let before = studio.heard.len();
    studio.seek(playing, ms(4_000)).unwrap();
    studio.pass_time(ms(2_000));
    assert_eq!(studio.snapshot().position, ms(4_000));
    studio.play();
    studio.pass_time(ms(300));
    assert_eq!(beginnings(&studio.heard[before..]), [(1, 4 * SECOND)]);
}

#[test]
fn a_seek_back_over_the_seam_plays_what_follows_again() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 3 * SECOND).item(), true);
    studio.set_next(first, TestMedia::new(2, 9 * SECOND).item()).unwrap();
    // By now the first seconds of the second item are on the tape.
    studio.pass_time(ms(1_000));
    studio.seek(first, ms(500)).unwrap();
    studio.pass_time(ms(5_000));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (1, SECOND / 2), (2, 0)]);
}

#[test]
fn a_seek_to_the_end_goes_on_with_what_follows() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 60 * SECOND).item(), true);
    studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    studio.pass_time(ms(500));
    studio.seek(first, ms(99_000)).unwrap();
    assert_eq!(studio.snapshot().position, ms(60_000));
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (2, 0)]);
    assert_eq!(studio.story(), ["opened 1", "started 1", "opened 2", "ended 1", "started 2", "ended 2"]);
}

#[test]
fn what_follows_can_change_while_it_is_already_on_the_tape() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 2 * SECOND).item(), true);
    studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    studio.pass_time(ms(1_500));
    studio.set_next(first, TestMedia::new(3, SECOND).item()).unwrap();
    studio.pass_time(ms(200));
    studio.set_next(first, TestMedia::new(4, SECOND).item()).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), [frames(1, 0..2 * SECOND), frames(4, 0..SECOND)].concat());
}

#[test]
fn what_follows_can_be_taken_back_while_it_is_already_on_the_tape() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 2 * SECOND).item(), true);
    studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    studio.pass_time(ms(1_500));
    studio.clear_next(first).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), frames(1, 0..2 * SECOND));
    assert_eq!(studio.snapshot().position, ms(2_000));
}

#[test]
fn what_has_begun_cannot_be_taken_back_and_the_host_is_told() {
    let mut studio = Studio::with_latency(ms(200));
    let first = studio.load(TestMedia::new(1, 2 * SECOND).item(), true);
    let second = studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    // The output has taken the first frames of the second item, though they are not heard yet.
    studio.pass_until(|studio| studio.snapshot().position >= ms(1_900));
    assert_eq!(studio.snapshot().playing, Some(first));
    assert_eq!(studio.clear_next(first), Err(NotCurrent));
    assert_eq!(studio.set_next(first, TestMedia::new(3, SECOND).item()), Err(NotCurrent));
    studio.pass_until(|studio| studio.snapshot().playing == Some(second));
    studio.set_next(second, TestMedia::new(3, SECOND).item()).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), [frames(1, 0..2 * SECOND), frames(2, 0..SECOND), frames(3, 0..SECOND)].concat());
}

#[test]
fn what_is_opened_late_still_follows_without_a_gap() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 2 * SECOND).item(), true);
    studio.pass_time(ms(300));
    studio.opening_stalled = true;
    studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    // The first item has long been written to its end, and the silence after it as well.
    studio.pass_until(|studio| studio.snapshot().position >= ms(1_900));
    studio.opening_stalled = false;
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), [frames(1, 0..2 * SECOND), frames(2, 0..SECOND)].concat());
}

#[test]
fn what_is_opened_too_late_follows_as_soon_as_it_can() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, SECOND).item(), true);
    studio.pass_time(ms(300));
    studio.opening_stalled = true;
    let second = studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    studio.pass_time(ms(2_000));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.playing, snapshot.phase, snapshot.position), (Some(second), Phase::Buffering, ms(0)));
    studio.opening_stalled = false;
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (2, 0)]);
    assert_eq!(studio.story(), ["opened 1", "started 1", "ended 1", "opened 2", "started 2", "ended 2"]);
}

#[test]
fn a_pause_loses_nothing_and_its_length_does_not_count() {
    let mut studio = Studio::with_latency(ms(150));
    studio.load(TestMedia::new(1, 2 * SECOND).item(), true);
    studio.pass_time(ms(700));
    for _ in 0..3 {
        studio.pause();
        let paused_at = studio.snapshot().position;
        studio.pass_time(ms(1_230));
        assert_eq!(studio.snapshot().position, paused_at);
        assert!(!studio.snapshot().advancing);
        studio.play();
        studio.pass_time(ms(200));
    }
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(beginnings(studio.sound()), [(1, 0)]);
    let heard = studio.sound().iter().filter(|heard| **heard != Heard::Silence).count();
    assert_eq!(heard as u64, 2 * SECOND);
}

#[test]
fn nothing_works_during_a_pause() {
    let mut studio = Studio::new();
    studio.load(TestMedia::new(1, 60 * SECOND).item(), true);
    studio.pass_time(ms(1_000));
    studio.pause();
    studio.pass_time(ms(100));
    let steps = studio.recorder_steps;
    studio.pass_time(ms(10_000));
    assert_eq!(studio.recorder_steps, steps);
    assert_eq!(studio.desk.session.borrow().next_change(studio.desk.now), None);
}

#[test]
fn an_item_can_get_ready_without_being_heard() {
    let mut studio = Studio::new();
    studio.load(TestMedia::new(1, SECOND).item().starting_at(ms(250)), false);
    studio.pass_time(ms(500));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.phase, snapshot.play_requested, snapshot.position), (Phase::Ready, false, ms(250)));
    assert_eq!(snapshot.duration, Some(ms(1_000)));
    assert_eq!(studio.story(), ["opened 1"]);
    studio.play();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), frames(1, SECOND / 4..SECOND));
}

#[test]
fn a_start_past_the_end_is_the_head() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, SECOND).item().starting_at(ms(1_000)), true);
    studio.set_next(first, TestMedia::new(2, SECOND).item().starting_at(ms(900))).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), [frames(1, 0..SECOND), frames(2, SECOND * 9 / 10..SECOND)].concat());
}

#[test]
fn bytes_that_do_not_keep_up_are_waited_for() {
    let mut studio = Studio::new();
    studio.load(TestMedia::new(1, 20 * SECOND).item(), true);
    studio.pass_time(ms(1_000));
    studio.stalled = true;
    studio.pass_time(ms(10_000));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.phase, snapshot.play_requested, snapshot.advancing), (Phase::Buffering, true, false));
    assert_eq!(snapshot.position, snapshot.buffered);
    studio.stalled = false;
    studio.pass_until(phase(Phase::Ended));
    let heard: Vec<_> = studio.sound().iter().copied().filter(|heard| *heard != Heard::Silence).collect();
    assert_eq!(heard, frames(1, 0..20 * SECOND));
}

#[test]
fn a_failure_is_told_after_everything_before_it_was_heard_and_can_be_tried_again() {
    let mut studio = Studio::new();
    let broken = TestMedia { broken_at: Some(SECOND), ..TestMedia::new(1, 3 * SECOND) };
    let playing = studio.load(broken.item(), true);
    studio.set_next(playing, TestMedia::new(2, SECOND).item()).unwrap();
    studio.pass_until(phase(Phase::Failed));
    assert_eq!(studio.sound(), frames(1, 0..SECOND));
    assert_eq!(studio.story(), ["opened 1", "opened 2", "started 1", "failed 1"], "nothing follows a failure");
    assert_eq!(studio.snapshot().position, ms(1_000));
    studio.pass_time(ms(1_000));
    assert_eq!(studio.sound().len() as u64, SECOND);

    // The bytes are still broken there, but not before.
    studio.seek(playing, ms(400)).unwrap();
    studio.pass_until(phase(Phase::Failed));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (1, SECOND * 4 / 10)]);
    assert_eq!(studio.snapshot().playing, Some(playing));
}

#[test]
fn an_item_that_cannot_be_opened_fails() {
    let mut studio = Studio::new();
    let unopenable = TestMedia { unopenable: true, ..TestMedia::new(1, SECOND) };
    studio.load(unopenable.item(), true);
    studio.pass();
    assert_eq!(studio.phase(), Phase::Failed);
    assert_eq!(studio.story(), ["failed 1"]);
}

#[test]
fn what_follows_and_cannot_be_opened_leaves_its_place_to_another() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 2 * SECOND).item(), true);
    studio.set_next(first, TestMedia { unopenable: true, ..TestMedia::new(2, SECOND) }.item()).unwrap();
    studio.pass_time(ms(1_000));
    assert_eq!(studio.story(), ["opened 1", "failed 2", "started 1"]);
    studio.set_next(first, TestMedia::new(3, SECOND).item()).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), [frames(1, 0..2 * SECOND), frames(3, 0..SECOND)].concat());
}

#[test]
fn after_the_end_there_are_three_ways_on() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, SECOND).item(), true);
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.snapshot().position, ms(1_000));
    studio.seek(first, ms(800)).unwrap();
    studio.pass_until(phase(Phase::Ended));
    let second = studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.snapshot().playing, Some(second));
    studio.load(TestMedia::new(3, SECOND).item(), true);
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (1, SECOND * 8 / 10), (2, 0), (3, 0)]);
}

#[test]
fn the_last_sound_is_heard_to_its_end_even_if_the_output_is_wrong_about_it() {
    let mut studio = Studio::with_latency(ms(100));
    studio.early = ms(40);
    studio.load(TestMedia::new(1, SECOND).item(), true);
    studio.pass_until(phase(Phase::Ended));
    studio.pass_time(ms(1_000));
    assert_eq!(studio.sound(), frames(1, 0..SECOND));
    assert!(!studio.running, "the output is not left running for good");
}

#[test]
fn an_output_that_learns_better_is_believed_even_after_the_last_sound_was_taken() {
    let mut studio = Studio::with_latency(ms(300));
    studio.early = ms(150);
    studio.load(TestMedia::new(1, SECOND / 4).item(), true);
    // The output has taken the whole item by now, and only silence comes after this.
    studio.pass_until(|studio| studio.running);
    studio.pass_time(ms(50));
    studio.early = Duration::ZERO;
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), frames(1, 0..SECOND / 4), "it is not over before all of it was heard");
}

#[test]
fn what_comes_right_after_the_end_does_not_wait_for_the_output_to_start_again() {
    let mut studio = Studio::with_latency(ms(200));
    let first = studio.load(TestMedia::new(1, SECOND).item(), true);
    studio.pass_until(phase(Phase::Ended));
    studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    studio.pass_time(ms(300));
    let silence = studio.sound().iter().filter(|heard| **heard == Heard::Silence).count();
    assert!(silence <= 200 * SECOND as usize / 1_000, "no more than what the output had taken already: {silence}");
}

#[test]
fn an_output_that_takes_much_at_once_does_not_begin_with_a_hole() {
    let mut studio = Studio::with_latency(ms(1_500));
    studio.recorder_pace = Some(300);
    studio.load(TestMedia::new(1, 4 * SECOND).item(), true);
    studio.pass_until(phase(Phase::Ended));
    studio.pass_time(ms(1_500));
    let silence = studio.sound().iter().filter(|heard| **heard == Heard::Silence).count();
    assert_eq!((beginnings(studio.sound()), studio.sound().len() as u64, silence), (vec![(1, 0)], 4 * SECOND, 0));
}

#[test]
fn another_output_goes_on_where_the_lost_one_stopped() {
    let mut studio = Studio::with_latency(ms(150));
    let first = studio.load(TestMedia::new(1, 2 * SECOND).item(), true);
    studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    studio.pass_time(ms(1_000));
    let position = studio.snapshot().position;
    studio.unplug();
    assert_eq!(studio.snapshot().position, position);
    studio.pass_until(phase(Phase::Ended));
    // What the lost output had taken and not played is heard from the new one.
    assert_eq!(beginnings(studio.sound()), [(1, 0), (2, 0)]);
}

#[test]
fn without_an_output_a_playing_fails_and_can_be_tried_again() {
    let mut studio = Studio::new();
    studio.no_output = true;
    let playing = studio.load(TestMedia::new(1, SECOND).item(), true);
    studio.pass();
    assert_eq!(studio.phase(), Phase::Failed);
    studio.no_output = false;
    studio.seek(playing, ms(0)).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), frames(1, 0..SECOND));
}

#[test]
fn stopping_silences_everything_at_once() {
    let mut studio = Studio::with_latency(ms(150));
    studio.load(TestMedia::new(1, 5 * SECOND).item(), true);
    studio.pass_time(ms(1_000));
    let before = studio.heard.len();
    studio.stop();
    studio.pass_time(ms(1_000));
    assert!(studio.heard[before..].iter().all(|heard| *heard == Heard::Silence));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.phase, snapshot.playing, snapshot.play_requested), (Phase::Idle, None, false));
}

#[test]
fn commands_about_another_playing_change_nothing() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, SECOND).item(), true);
    let second = studio.set_next(first, TestMedia::new(2, 2 * SECOND).item()).unwrap();
    assert_eq!(studio.seek(second, ms(0)), Err(NotCurrent), "it is not the current one yet");
    studio.pass_until(|studio| studio.snapshot().playing == Some(second));
    // The host has not heard of it yet, and means the first one.
    assert_eq!(studio.seek(first, ms(0)), Err(NotCurrent));
    assert_eq!(studio.clear_next(first), Err(NotCurrent));
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), [frames(1, 0..SECOND), frames(2, 0..2 * SECOND)].concat());
}

#[test]
fn a_length_that_was_only_estimated_limits_nothing() {
    let mut studio = Studio::new();
    let playing = studio
        .load(TestMedia { stated: Some(Length::Estimated(SECOND)), ..TestMedia::new(1, 12 * SECOND) }.item(), true);
    studio.pass_until(|studio| studio.snapshot().position >= ms(2_000));
    assert_eq!(studio.snapshot().duration, Some(studio.snapshot().position));
    studio.seek(playing, ms(11_000)).unwrap();
    assert_eq!(studio.snapshot().position, ms(11_000));
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (1, 11 * SECOND)]);
    assert_eq!(studio.snapshot().duration, Some(ms(12_000)), "played through, the length is known");
}

#[test]
fn a_length_that_is_stated_wrongly_does_not_hold_the_position() {
    let mut studio = Studio::new();
    studio.load(TestMedia { stated: Some(Length::Exact(SECOND)), ..TestMedia::new(1, 12 * SECOND) }.item(), true);
    // So long that the end is not written yet by then.
    studio.pass_time(ms(3_000));
    assert!(studio.snapshot().position >= ms(2_000));
    studio.pass_until(phase(Phase::Ended));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.position, snapshot.duration), (ms(12_000), Some(ms(12_000))));
}

#[test]
fn an_item_without_sound_is_over_at_once() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 0).item(), true);
    studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), frames(2, 0..SECOND));
}

#[test]
fn the_next_item_is_opened_shortly_before_it_is_needed() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 30 * SECOND).item(), true);
    studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
    studio.pass_until(|studio| studio.snapshot().position >= ms(9_900));
    assert_eq!(studio.story(), ["opened 1", "started 1"]);
    studio.pass_until(|studio| studio.snapshot().position >= ms(10_100));
    assert_eq!(studio.story(), ["opened 1", "started 1", "opened 2"]);
}

#[test]
fn another_rate_is_timed_by_its_own_frames() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia { rate: 44_100, ..TestMedia::new(1, 44_100 * 2) }.item(), true);
    studio.set_next(first, TestMedia { rate: 44_100, ..TestMedia::new(2, 44_100) }.item()).unwrap();
    studio.pass_until(phase(Phase::Ended));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.position, snapshot.duration), (ms(1_000), Some(ms(1_000))));
    let started = studio.heard.iter().position(|heard| *heard != Heard::Silence).unwrap();
    // Three seconds of sound, give or take the sound that ends within the last frame.
    let length = studio.heard.iter().rposition(|heard| *heard != Heard::Silence).unwrap() + 1 - started;
    assert!(length.abs_diff(3 * SECOND as usize) <= 40, "{length} frames");
}

#[test]
fn a_seek_does_not_wait_for_what_follows() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 4 * SECOND).item(), true);
    studio.set_next(first, TestMedia { stuck_at: Some(SECOND), ..TestMedia::new(2, 9 * SECOND) }.item()).unwrap();
    studio.pass_time(ms(1_000));
    studio.seek(first, ms(3_000)).unwrap();
    studio.pass_time(ms(500));
    assert_eq!(studio.phase(), Phase::Ready);
    studio.pass_until(phase(Phase::Buffering));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (1, 3 * SECOND), (2, 0)]);
}

#[test]
fn another_output_does_not_wait_for_what_follows() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 4 * SECOND).item(), true);
    studio.set_next(first, TestMedia { stuck_at: Some(SECOND), ..TestMedia::new(2, 9 * SECOND) }.item()).unwrap();
    studio.pass_time(ms(1_000));
    studio.unplug();
    studio.pass_until(phase(Phase::Buffering));
    studio.pass_until(phase(Phase::Ready));
    studio.pass_until(phase(Phase::Buffering));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (2, 0)]);
}

#[test]
fn another_try_is_not_mistaken_for_the_one_that_was_given_up() {
    let mut studio = Studio::new();
    studio.opening_stalled = true;
    studio.no_output = true;
    let playing = studio.load(TestMedia::new(1, SECOND).item(), true);
    studio.pass();
    assert_eq!(studio.phase(), Phase::Failed);
    studio.no_output = false;
    studio.seek(playing, ms(0)).unwrap();
    studio.pass();
    // The first opening ends only now, since it was cancelled.
    studio.finish_first_opening();
    assert_eq!(studio.phase(), Phase::Buffering);
    studio.opening_stalled = false;
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), frames(1, 0..SECOND));
}

#[test]
fn what_was_written_for_a_lost_output_says_nothing_about_the_next_one() {
    for steps in 0..30 {
        let mut studio = Studio::new();
        studio.stalled = true;
        studio.load(TestMedia::new(1, SECOND).item(), true);
        studio.pass();
        studio.record_steps(steps);
        studio.unplug();
        studio.pass();
        // It was in the middle of this when the output changed.
        studio.finish_record_steps(1);
        let snapshot = studio.snapshot();
        assert_eq!((snapshot.phase, snapshot.buffered), (Phase::Buffering, ms(0)), "after {steps} steps");
        studio.stalled = false;
        studio.pass_until(phase(Phase::Ended));
        assert_eq!(studio.sound(), frames(1, 0..SECOND), "after {steps} steps");
    }
}

#[test]
fn a_seek_past_the_end_before_the_length_is_known_ends_there() {
    let mut studio = Studio::new();
    studio.opening_stalled = true;
    let playing = studio.load(TestMedia::new(1, SECOND).item(), true);
    studio.seek(playing, ms(5_000)).unwrap();
    studio.opening_stalled = false;
    studio.pass_until(phase(Phase::Ended));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.position, snapshot.duration), (ms(1_000), Some(ms(1_000))));
}

#[test]
fn a_seek_past_the_end_of_an_estimated_length_ends_where_the_media_does() {
    let mut studio = Studio::new();
    let playing = studio.load(
        TestMedia { stated: Some(Length::Estimated(30 * SECOND)), ..TestMedia::new(1, 12 * SECOND) }.item(),
        true,
    );
    studio.pass_time(ms(500));
    studio.seek(playing, ms(20_000)).unwrap();
    studio.pass_until(phase(Phase::Ended));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.position, snapshot.duration), (ms(12_000), Some(ms(12_000))));
}

#[test]
fn a_start_past_an_estimated_length_is_where_it_says() {
    let mut studio = Studio::new();
    let longer = TestMedia { stated: Some(Length::Estimated(SECOND)), ..TestMedia::new(1, 12 * SECOND) };
    let first = studio.load(longer.item().starting_at(ms(2_000)), true);
    let shorter = TestMedia { stated: Some(Length::Estimated(9 * SECOND)), ..TestMedia::new(2, SECOND) };
    studio.set_next(first, shorter.item().starting_at(ms(2_000))).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), [frames(1, 2 * SECOND..12 * SECOND), frames(2, 0..SECOND)].concat());
}

/// At another rate the last frames of an item are mixed with the first ones of what follows. The lengths of these let the
/// output take the sound up to ten frames before the end of the first one, when it has taken `TAKEN`.
fn two_of_another_rate() -> [Item; 2] {
    [TestMedia::new(1, 44_155), TestMedia::new(MEDIA_NUMBERS, 44_100)]
        .map(|media| TestMedia { rate: 44_100, ..media }.item())
}

const TAKEN: u64 = 8_000;

#[test]
fn what_is_taken_back_leaves_no_trace_in_the_sound_before_it() {
    let mut plain = Studio::with_latency(ms(50));
    let [item, _] = two_of_another_rate();
    plain.load(item, true);
    plain.pass_until(phase(Phase::Ended));

    let mut studio = Studio::with_latency(ms(50));
    let [item, what_follows] = two_of_another_rate();
    let playing = studio.load(item, true);
    studio.set_next(playing, what_follows).unwrap();
    studio.pass_until(|studio| studio.taken() == TAKEN);
    studio.clear_next(playing).unwrap();
    let later = studio.heard.len() + studio.held();
    studio.pass_until(phase(Phase::Ended));
    assert!(plain.heard[later..].iter().any(|heard| *heard != Heard::Silence));
    assert_eq!(studio.heard[later..], plain.heard[later..studio.heard.len()]);
}

#[test]
fn what_is_opened_in_the_last_moment_sounds_as_if_it_had_been_there() {
    let mut plain = Studio::with_latency(ms(50));
    let [item, what_follows] = two_of_another_rate();
    let playing = plain.load(item, true);
    plain.set_next(playing, what_follows).unwrap();
    plain.pass_until(phase(Phase::Ended));

    let mut studio = Studio::with_latency(ms(50));
    let [item, what_follows] = two_of_another_rate();
    let playing = studio.load(item, true);
    studio.pass_until(|studio| studio.taken() == TAKEN);
    studio.set_next(playing, what_follows).unwrap();
    let later = studio.heard.len() + studio.held();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.heard[later..], plain.heard[later..studio.heard.len()]);
}

#[test]
fn the_end_stays_the_end_when_the_output_is_lost() {
    let mut studio = Studio::new();
    let playing = studio.load(TestMedia::new(1, SECOND).item(), true);
    studio.pass_until(phase(Phase::Ended));
    studio.unplug();
    studio.pass_time(ms(100));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.phase, snapshot.position, snapshot.buffered), (Phase::Ended, ms(1_000), ms(1_000)));
    studio.seek(playing, ms(900)).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (1, SECOND * 9 / 10)]);
}

#[test]
fn what_follows_and_breaks_off_leaves_its_place_to_another() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 3 * SECOND).item(), true);
    let broken = TestMedia { broken_at: Some(SECOND / 2), ..TestMedia::new(2, 9 * SECOND) };
    studio.set_next(first, broken.item()).unwrap();
    studio.pass_time(ms(1_000));
    assert_eq!(studio.story(), ["opened 1", "opened 2", "failed 2", "started 1"]);
    studio.set_next(first, TestMedia::new(3, SECOND).item()).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(studio.sound(), [frames(1, 0..3 * SECOND), frames(3, 0..SECOND)].concat());
}

#[test]
fn what_has_begun_to_follow_is_heard_up_to_where_it_breaks_off() {
    let mut studio = Studio::with_latency(ms(500));
    let first = studio.load(TestMedia::new(1, SECOND).item(), true);
    // Slow enough for the output to be past the end of the first item when the second one breaks off.
    studio.recorder_pace = Some(90);
    let broken = TestMedia { broken_at: Some(SECOND / 2), ..TestMedia::new(2, 9 * SECOND) };
    studio.set_next(first, broken.item()).unwrap();
    studio.pass_until(phase(Phase::Failed));
    let sound: Vec<_> = studio.sound().iter().copied().filter(|heard| *heard != Heard::Silence).collect();
    assert_eq!(sound, [frames(1, 0..SECOND), frames(2, 0..SECOND / 2)].concat());
}

#[test]
fn nothing_of_the_hosts_is_let_go_of_within_the_session() {
    // The studio sees to that in every test. This is what the others do not come by.
    let mut studio = Studio::new();
    let broken = TestMedia { broken_at: Some(SECOND / 2), ..TestMedia::new(1, SECOND) };
    let first = studio.load(broken.item(), true);
    studio.pass_time(ms(100));
    // The failure is known, and nobody will be told.
    studio.seek(first, ms(0)).unwrap();
    studio.load(TestMedia::new(2, SECOND).item(), true);
    assert_eq!(studio.set_next(first, TestMedia::new(3, SECOND).item()), Err(NotCurrent));

    // The recorder comes to the failure when the seek has already made it meaningless.
    for steps in 0..12 {
        let mut studio = Studio::new();
        studio.stalled = true;
        let playing = studio.load(broken.item(), true);
        studio.pass();
        studio.record_steps(steps);
        studio.seek(playing, ms(0)).unwrap();
        studio.finish_record_steps(1);
    }
}

#[test]
fn a_seek_that_failed_is_tried_again_even_to_the_same_place() {
    let mut studio = Studio::new();
    let playing = studio.load(TestMedia { stumbles: true, ..TestMedia::new(1, 10 * SECOND) }.item(), true);
    studio.pass_time(ms(300));
    studio.pause();
    for _ in 0..2 {
        studio.seek(playing, ms(7_000)).unwrap();
        studio.pass_time(ms(100));
    }
    let before = studio.heard.len();
    studio.play();
    studio.pass_until(phase(Phase::Ended));
    let after: Vec<_> = studio.heard[before..].iter().copied().filter(|heard| *heard != Heard::Silence).collect();
    assert_eq!(after, frames(1, 7 * SECOND..10 * SECOND));
}

#[test]
fn an_item_comes_to_its_end_even_if_what_follows_does_not_come() {
    // Nothing of what follows comes, or its first moments and no more.
    let rates = [RATE, 11_025, 44_100].into_iter().flat_map(|rate| [1, rate / 80].map(|stuck| (rate, stuck)));
    for (rate, stuck) in rates {
        let frames = u64::from(rate);
        let mut studio = Studio::new();
        let media = |number, stuck_at| TestMedia { rate, stuck_at, ..TestMedia::new(number, frames) };
        let first = studio.load(media(1, None).item(), true);
        let second = studio.set_next(first, media(2, Some(stuck.into())).item()).unwrap();
        studio.pass_time(ms(1_500));
        let snapshot = studio.snapshot();
        let state = (snapshot.playing, snapshot.phase, snapshot.advancing, studio.running);
        assert_eq!(state, (Some(second), Phase::Buffering, false, false), "at {rate} Hz, stuck at frame {stuck}");
        studio.unstuck = true;
        studio.pass_until(phase(Phase::Ended));
        assert_eq!(studio.snapshot().position, ms(1_000));
    }
}

#[test]
fn what_follows_and_breaks_off_in_its_first_moments_is_told_of_at_once() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 30 * SECOND).item(), true);
    let broken = TestMedia { broken_at: Some(20), ..TestMedia::new(2, SECOND) };
    studio.set_next(first, broken.item()).unwrap();
    // It is opened 20 s before the end.
    studio.pass_until(|studio| studio.snapshot().position >= ms(10_100));
    assert_eq!(studio.story(), ["opened 1", "started 1", "opened 2", "failed 2"]);

    // As the current item it is heard as far as it goes.
    studio.load(broken.item(), true);
    let before = studio.heard.len();
    studio.pass_until(phase(Phase::Failed));
    let after: Vec<_> = studio.heard[before..].iter().copied().filter(|heard| *heard != Heard::Silence).collect();
    assert_eq!(after, frames(2, 0..20));
}

#[test]
fn what_is_skipped_when_an_output_breaks_is_no_more_than_it_had_taken() {
    let latency = ms(150);
    let mut studio = Studio::with_latency(latency);
    studio.load(TestMedia::new(1, 3 * SECOND).item(), true);
    studio.pass_time(ms(1_000));
    let position = studio.snapshot().position;
    studio.break_output();
    // Nobody sees to it for a while.
    studio.pass_time(ms(500));
    studio.unplug();
    let resumed = studio.snapshot().position;
    assert!((position..=position + latency).contains(&resumed), "from {position:?} to {resumed:?}");
    studio.pass_until(phase(Phase::Ended));
    let resumed = duration_to_frames(resumed, RATE);
    assert_eq!(beginnings(studio.sound()), [(1, 0), (1, resumed)]);
}

#[test]
fn an_interruption_holds_the_position_back_and_is_made_up_for() {
    let latency = ms(300);
    let mut studio = Studio::with_latency(latency);
    studio.load(TestMedia::new(1, 40 * SECOND).item(), true);
    studio.pass_time(ms(1_000));
    // The sound comes in bits for a while, once what was prepared is used up, and then as it should.
    studio.recorder_pace = Some(40);
    let mut lag = 0;
    for _ in 0..2_500 {
        studio.pass();
        if let Some(heard) = studio.said_to_be_heard() {
            assert!(heard <= studio.heard_to, "{heard} frames instead of {}", studio.heard_to);
            lag = lag.max(studio.heard_to - heard);
        }
    }
    assert!((1..=duration_to_frames(latency, RATE)).contains(&lag), "{lag} frames behind");
    studio.recorder_pace = None;
    studio.pass_time(ms(1_500));
    assert_eq!(studio.said_to_be_heard(), Some(studio.heard_to));
}

#[test]
fn nothing_at_all_is_not_enough_to_begin_with() {
    let (sender, done) = std::sync::mpsc::channel();
    // On a thread of its own, since a session that does not come to rest never comes back.
    std::thread::spawn(move || {
        let nothing = Config { start_buffer: Duration::ZERO, resume_buffer: Duration::ZERO, ..Config::default() };
        let mut studio = Studio::with(Duration::ZERO, nothing);
        studio.load(TestMedia::new(1, SECOND).item(), true);
        studio.pass_until(phase(Phase::Ended));
        assert_eq!(studio.sound(), frames(1, 0..SECOND));
        sender.send(()).unwrap();
    });
    done.recv_timeout(Duration::from_secs(20)).expect("the session does not come to rest");
}

#[test]
fn a_full_tape_is_enough_to_begin_with_whatever_was_asked_for() {
    // An output that takes more at once than a tape can hold at all.
    let mut studio = Studio::with_latency(Duration::from_secs(1_100));
    studio.load(TestMedia::new(1, 1_200 * SECOND).item(), false);
    studio.pass();
    let snapshot = studio.snapshot();
    assert_eq!(snapshot.phase, Phase::Ready, "{:?} are ready to be heard", snapshot.buffered);
}

/// The recorder is this far ahead of what is heard at most.
const AHEAD: Duration = Duration::from_secs(9);

/// Of this one it can only be estimated where something is, and what is there comes `misled` frames later in the media.
fn misleading(number: u64, misled: i64) -> TestMedia {
    TestMedia { misled: Some(misled), ..TestMedia::new(number, 20 * SECOND) }
}

#[test]
fn an_estimated_position_runs_on_until_the_end_puts_it_right() {
    for misled in [700, -700] {
        let mut studio = Studio::new();
        let first = studio.load(misleading(1, misled).item(), true);
        studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
        studio.pass_time(ms(500));
        assert!(!studio.snapshot().is_estimated);
        assert!(studio.snapshot().buffered < AHEAD);
        studio.seek_near(first, ms(10_000)).unwrap();
        let snapshot = studio.snapshot();
        assert_eq!((snapshot.position, snapshot.is_estimated), (ms(10_000), true));

        let real = (10 * SECOND).saturating_add_signed(misled);
        let (mut was_estimated, mut was_put_right) = (false, false);
        while studio.snapshot().playing == Some(first) {
            studio.pass();
            let snapshot = studio.snapshot();
            assert!(snapshot.playing != Some(first) || snapshot.buffered <= ms(20_000));
            let (Some(Heard::Frame(1, frame)), Some(playing)) = (studio.heard.last().copied(), snapshot.playing) else {
                continue;
            };
            if playing == first && frame >= real {
                let off = if snapshot.is_estimated { misled } else { 0 };
                assert_eq!(snapshot.position, frames_to_duration((frame + 1).saturating_add_signed(-off), RATE));
                was_estimated |= snapshot.is_estimated;
                was_put_right |= !snapshot.is_estimated;
                assert_eq!(snapshot.duration, Some(ms(20_000)));
            }
        }
        assert!(was_estimated && was_put_right);
        studio.pass_until(phase(Phase::Ended));
        let from = beginnings(studio.sound());
        assert_eq!(from, [(1, 0), (1, real), (2, 0)], "what follows does so without a gap");
        let last = studio.heard.iter().rposition(|heard| matches!(heard, Heard::Frame(1, _))).unwrap();
        assert_eq!(studio.heard[last..=last + 1], [Heard::Frame(1, 20 * SECOND - 1), Heard::Frame(2, 0)]);
    }
}

#[test]
fn a_position_is_not_estimated_if_it_does_not_have_to_be() {
    let mut studio = Studio::new();
    let playing = studio.load(misleading(1, 700).item(), true);
    studio.pass_time(ms(3_000));
    // This was read already. Nobody knows before the recorder has gone there.
    studio.seek_near(playing, ms(1_000)).unwrap();
    assert!(studio.snapshot().is_estimated);
    studio.pass_time(ms(100));
    assert!(!studio.snapshot().is_estimated);
    assert_eq!(beginnings(&studio.heard), [(1, 0), (1, SECOND)]);
    // The head of a media is where it is, and another media has what it takes to find everything.
    studio.seek_near(playing, ms(0)).unwrap();
    assert!(!studio.snapshot().is_estimated);
    let playing = studio.load(TestMedia::new(2, 20 * SECOND).item(), true);
    studio.pass_time(ms(100));
    studio.seek_near(playing, ms(10_000)).unwrap();
    assert!(!studio.snapshot().is_estimated);
}

#[test]
fn an_exact_seek_is_exact_whatever_was_estimated_before() {
    for pause in [ms(0), ms(200)] {
        let mut studio = Studio::new();
        let playing = studio.load(misleading(1, 700).item(), true);
        studio.pass_time(ms(300));
        studio.pause();
        let before = studio.heard.len();
        studio.seek_near(playing, ms(10_000)).unwrap();
        studio.pass_time(pause);
        // To the same place, as far as anyone can tell.
        studio.seek(playing, ms(10_000)).unwrap();
        assert!(!studio.snapshot().is_estimated);
        studio.play();
        studio.pass_time(ms(300));
        assert_eq!(beginnings(&studio.heard[before..]), [(1, 10 * SECOND)]);
        assert!(!studio.snapshot().is_estimated);
    }
}

#[test]
fn an_exact_seek_to_where_the_estimate_led_still_goes_there() {
    let mut studio = Studio::new();
    studio.stalled = true;
    let playing = studio.load(misleading(1, 700).item().starting_near(ms(10_000)), true);
    studio.pass_time(ms(100));
    // It was opened at the estimate, and nothing of it was read yet.
    studio.seek(playing, ms(10_000)).unwrap();
    studio.stalled = false;
    studio.pass_time(ms(300));
    assert_eq!(beginnings(&studio.heard), [(1, 10 * SECOND)]);
}

#[test]
fn a_new_output_goes_on_with_the_same_sound_after_an_estimate() {
    let mut studio = Studio::new();
    let playing = studio.load(misleading(1, 700).item(), true);
    studio.pass_time(ms(300));
    studio.seek_near(playing, ms(10_000)).unwrap();
    // While it is estimated, and when that has been put right.
    for at in [ms(10_500), ms(19_000)] {
        studio.pass_until(|studio| studio.snapshot().position >= at);
        let is_estimated = studio.snapshot().is_estimated;
        assert_eq!(is_estimated, at == ms(10_500));
        let next = studio.heard.iter().rev().find_map(|heard| match heard {
            Heard::Frame(1, frame) => Some(frame + 1),
            _ => None,
        });
        let before = studio.heard.len();
        studio.unplug();
        studio.pass_time(ms(300));
        assert_eq!(beginnings(&studio.heard[before..]), [(1, next.unwrap())]);
        assert_eq!(studio.snapshot().is_estimated, is_estimated);
    }
}

#[test]
fn an_item_can_begin_at_an_estimate() {
    let mut studio = Studio::new();
    let first = studio.load(misleading(1, 700).item().starting_near(ms(18_000)), true);
    assert!(studio.snapshot().is_estimated);
    studio.set_next(first, misleading(2, -700).item().starting_near(ms(18_000))).unwrap();
    studio.pass_until(|studio| studio.snapshot().playing != Some(first));
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(beginnings(studio.sound()), [(1, 18 * SECOND + 700), (2, 18 * SECOND - 700)]);
    assert_eq!((studio.snapshot().position, studio.snapshot().is_estimated), (ms(20_000), false));
}

#[test]
fn an_estimate_that_leads_past_the_end_ends_there() {
    for is_start in [false, true] {
        let mut studio = Studio::new();
        let item = misleading(1, 700).item();
        let first = if is_start {
            studio.load(item.starting_near(ms(19_950)), true)
        } else {
            let first = studio.load(item, true);
            studio.pass_time(ms(300));
            studio.seek_near(first, ms(19_950)).unwrap();
            first
        };
        studio.set_next(first, TestMedia::new(2, SECOND).item()).unwrap();
        studio.pass_until(phase(Phase::Ended));
        assert_eq!(beginnings(studio.sound()).last(), Some(&(2, 0)));
        assert!(studio.time() < ms(3_000), "nothing of the rest is played");
        assert!(!studio.heard.iter().any(|heard| matches!(heard, Heard::Frame(1, frame) if *frame > SECOND)));
    }
}

#[test]
fn a_target_that_was_given_before_the_media_was_open_can_be_estimated() {
    let mut studio = Studio::new();
    studio.opening_stalled = true;
    studio.stalled = true;
    let playing = studio.load(misleading(1, 700).item(), true);
    studio.seek_near(playing, ms(10_000)).unwrap();
    assert!(studio.snapshot().is_estimated);
    studio.opening_stalled = false;
    studio.pass_time(ms(100));
    // It is open, and nobody has gone there yet.
    assert!(studio.snapshot().info.is_some() && studio.snapshot().is_estimated);
    studio.stalled = false;
    studio.pass_time(ms(500));
    assert!(studio.snapshot().is_estimated);
    assert_eq!(beginnings(&studio.heard), [(1, 10 * SECOND + 700)]);
}

#[test]
fn an_item_that_begins_close_to_its_head_does_so_exactly() {
    let mut studio = Studio::new();
    studio.stalled = true;
    studio.load(misleading(1, 700).item().starting_near(ms(50)), true);
    assert!(studio.snapshot().is_estimated, "nobody knows yet");
    studio.pass_time(ms(100));
    assert!(studio.snapshot().info.is_some() && !studio.snapshot().is_estimated);
    studio.stalled = false;
    studio.pass_time(ms(100));
    assert_eq!(beginnings(&studio.heard), [(1, SECOND / 20)]);
}

#[test]
fn what_follows_still_begins_at_an_estimate_when_it_is_opened_again() {
    let mut studio = Studio::new();
    let first = studio.load(TestMedia::new(1, 4 * SECOND).item(), true);
    studio.set_next(first, misleading(2, -700).item().starting_near(ms(18_000))).unwrap();
    studio.pass_time(ms(500));
    // It is on the tape already, and has to give way.
    studio.seek(first, ms(3_000)).unwrap();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (1, 3 * SECOND), (2, 18 * SECOND - 700)]);
}

#[test]
fn a_position_stays_estimated_when_the_playing_fails() {
    let mut studio = Studio::new();
    let playing = studio.load(TestMedia { broken_at: Some(12 * SECOND), ..misleading(1, 700) }.item(), true);
    studio.pass_time(ms(300));
    studio.seek_near(playing, ms(10_000)).unwrap();
    studio.pass_until(phase(Phase::Failed));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.position, snapshot.is_estimated), (frames_to_duration(12 * SECOND - 700, RATE), true));
}

#[test]
fn without_a_stated_length_nobody_learns_how_wrong_an_estimate_was() {
    let mut studio = Studio::new();
    let stated = Some(Length::Estimated(20 * SECOND));
    let playing = studio.load(TestMedia { stated, ..misleading(1, 700) }.item(), true);
    studio.pass_time(ms(300));
    studio.seek_near(playing, ms(10_000)).unwrap();
    studio.pass_until(phase(Phase::Ended));
    let snapshot = studio.snapshot();
    assert_eq!((snapshot.position, snapshot.is_estimated), (frames_to_duration(20 * SECOND - 700, RATE), true));
    assert_eq!(snapshot.duration, Some(ms(20_000)), "it is not taken for the length");
}

#[test]
fn where_an_earlier_seek_has_led_does_not_matter_any_more() {
    let mut studio = Studio::new();
    let playing = studio.load(misleading(1, 700).item(), true);
    studio.pass_time(ms(300));
    studio.stalled = true;
    studio.seek_near(playing, ms(10_000)).unwrap();
    studio.record_steps(0);
    studio.seek(playing, ms(12_000)).unwrap();
    // The recorder gets there when it is not wanted any more.
    studio.finish_record_steps(1);
    assert!(!studio.snapshot().is_estimated);
}

#[test]
fn what_a_seek_shows_about_the_media_is_told_from_then_on() {
    let seeking = |studio: &mut Studio| studio.snapshot().info.unwrap().seeking;
    let shown = Seeking::ReadThrough { estimate: None };
    let mistaken = || TestMedia { is_mistaken: true, ..TestMedia::new(1, 20 * SECOND) };
    let mut studio = Studio::new();
    let first = studio.load(mistaken().item(), true);
    studio.pass_time(ms(300));
    assert_eq!(seeking(&mut studio), Seeking::Direct);
    studio.stalled = true;
    studio.seek(first, ms(10_000)).unwrap();
    studio.record_steps(0);
    // Even if it is wanted somewhere else when the recorder gets there.
    studio.seek(first, ms(12_000)).unwrap();
    assert_eq!(seeking(&mut studio), Seeking::Direct);
    studio.finish_record_steps(1);
    assert_eq!(seeking(&mut studio), shown);
    studio.stalled = false;
    studio.pass_time(ms(300));
    let info = studio.snapshot().info.unwrap();
    assert_eq!((info.seeking, info.sample_rate, info.length), (shown, RATE, Length::Exact(20 * SECOND)));

    // One that has to go somewhere to begin shows it at once.
    studio.load(mistaken().item().starting_at(ms(5_000)), true);
    studio.pass_time(ms(300));
    assert_eq!(seeking(&mut studio), shown);
}

#[test]
fn a_new_output_goes_on_even_where_an_estimate_is_past_the_stated_end() {
    let mut studio = Studio::with(ms(40), Config { buffer: ms(500), ..Config::default() });
    let media = TestMedia { misled: Some(-15 * SECOND as i64), ..TestMedia::new(1, 60 * SECOND) };
    let playing = studio.load(media.item(), true);
    studio.pass_time(ms(300));
    studio.seek_near(playing, ms(58_000)).unwrap();
    // It is said to be at 58 s, and is at 43 s. Here it is at 46 s.
    studio.pass_until(|studio| studio.heard.last() == Some(&Heard::Frame(1, 46 * SECOND - 1)));
    assert_eq!(studio.snapshot().position, ms(60_000), "a media is not longer than it says");
    let before = studio.heard.len();
    studio.unplug();
    studio.pass_time(ms(300));
    assert_eq!(beginnings(&studio.heard[before..]), [(1, 46 * SECOND)]);
}

#[test]
fn a_new_output_goes_on_to_the_end_after_an_estimate_was_put_right() {
    let mut studio = Studio::new();
    // Counted from the estimate it ends at 19.9 s.
    let playing = studio.load(misleading(1, SECOND as i64 / 10).item(), true);
    studio.pass_time(ms(300));
    studio.seek_near(playing, ms(18_000)).unwrap();
    let last = 19 * SECOND + SECOND * 9 / 10;
    studio.pass_until(|studio| studio.heard.last() == Some(&Heard::Frame(1, last - 1)));
    assert_eq!((studio.snapshot().position, studio.snapshot().is_estimated), (ms(19_900), false));
    let before = studio.heard.len();
    studio.unplug();
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(beginnings(&studio.heard[before..]), [(1, last)]);
    assert!(studio.heard.contains(&Heard::Frame(1, 20 * SECOND - 1)), "nothing of the end is missing");
    assert_eq!(studio.snapshot().duration, Some(ms(20_000)));
}

#[test]
fn a_seek_to_where_it_is_already_shows_that_it_is_exact() {
    for start in [ms(12_000), ms(0)] {
        let mut studio = Studio::new();
        studio.stalled = true;
        let playing = studio.load(misleading(1, 700).item().starting_at(start), true);
        studio.pass_time(ms(100));
        // It is open there, and nothing has to be sought.
        studio.seek_near(playing, start).unwrap();
        studio.stalled = false;
        studio.pass_time(ms(300));
        assert_eq!(beginnings(&studio.heard), [(1, duration_to_frames(start, RATE))]);
        assert!(!studio.snapshot().is_estimated);
    }
}

#[test]
fn a_near_seek_from_an_estimate_that_was_put_right_knows_better() {
    let mut studio = Studio::new();
    let playing = studio.load(misleading(1, 700).item(), true);
    studio.pass_time(ms(300));
    studio.seek_near(playing, ms(18_000)).unwrap();
    studio.pass_time(ms(500));
    assert!(!studio.snapshot().is_estimated, "the end was prepared already");
    studio.seek_near(playing, ms(15_000)).unwrap();
    studio.pass_time(ms(300));
    assert_eq!(beginnings(&studio.heard).last(), Some(&(1, 15 * SECOND)));
    assert!(!studio.snapshot().is_estimated);
}

#[test]
fn what_is_known_about_an_estimate_is_still_shown_without_an_output() {
    let mut studio = Studio::new();
    let playing = studio.load(misleading(1, 700).item(), true);
    studio.pass_time(ms(300));
    studio.seek_near(playing, ms(18_000)).unwrap();
    studio.pass_time(ms(500));
    let before = studio.snapshot();
    assert!(!before.is_estimated);
    studio.no_output = true;
    studio.unplug();
    studio.pass_until(phase(Phase::Failed));
    let after = studio.snapshot();
    assert_eq!((after.position, after.is_estimated), (before.position, false));
}

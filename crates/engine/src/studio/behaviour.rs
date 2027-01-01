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
fn frames_the_media_lacks_are_silence_in_their_place() {
    let mut studio = Studio::new();
    studio.load(TestMedia { hole: Some((2_000, 1_777)), ..TestMedia::new(1, SECOND) }.item(), true);
    studio.pass_until(phase(Phase::Ended));
    let expected = [frames(1, 0..2_000), vec![Heard::Silence; 1_777], frames(1, 3_777..SECOND)].concat();
    assert_eq!(studio.sound(), expected);
    assert_eq!(studio.snapshot().position, ms(1_000));
}

#[test]
fn a_length_that_was_only_estimated_limits_nothing() {
    let mut studio = Studio::new();
    let playing = studio.load(TestMedia { estimate: Some(SECOND), ..TestMedia::new(1, 12 * SECOND) }.item(), true);
    studio.pass_until(|studio| studio.snapshot().position >= ms(2_000));
    assert_eq!(studio.snapshot().duration, Some(studio.snapshot().position));
    studio.seek(playing, ms(11_000)).unwrap();
    assert_eq!(studio.snapshot().position, ms(11_000));
    studio.pass_until(phase(Phase::Ended));
    assert_eq!(beginnings(studio.sound()), [(1, 0), (1, 11 * SECOND)]);
    assert_eq!(studio.snapshot().duration, Some(ms(12_000)), "played through, the length is known");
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

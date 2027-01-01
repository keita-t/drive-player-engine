//! What holds whatever the listener does: long random sequences of commands and mishaps.

use super::*;

/// A generator of numbers that look random and are the same in every run (splitmix64).
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ value >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ value >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        (value ^ value >> 31) % sides
    }
}

/// What the test knows about a playing.
#[derive(Clone, Copy)]
struct Known {
    id: PlayingId,
    media: TestMedia,
}

/// Whatever happens, the position is what is heard. In four parts, which run side by side.
macro_rules! whatever_happens {
    ($($name:ident: $seeds:expr;)*) => {$(
        #[test]
        fn $name() {
            $seeds.for_each(run);
        }
    )*};
}

whatever_happens! {
    the_position_is_what_is_heard_1: 0..100;
    the_position_is_what_is_heard_2: 100..200;
    the_position_is_what_is_heard_3: 200..300;
    the_position_is_what_is_heard_4: 300..400;
}

fn run(seed: u64) {
    let mut dice = Dice(seed);
    let mut studio = Studio::with_latency(Duration::from_millis(dice.roll(25) * 10));
    let mut known: Vec<Known> = Vec::new();
    // Playings that were said to follow, and then were not to.
    let mut revoked: Vec<PlayingId> = Vec::new();
    let mut number = 0;
    let mut item = |dice: &mut Dice| {
        number = number % 15 + 1;
        let frames = [0, 1, 50, 800, 5_000, 10_000, 33_000, 83_000][dice.roll(8) as usize];
        let mut media = TestMedia::new(number, frames);
        if dice.roll(10) == 0 {
            media.broken_at = Some(dice.roll(frames + 1));
        }
        media.unopenable = dice.roll(15) == 0;
        if dice.roll(6) == 0 {
            let stated = dice.roll(2 * frames + 1);
            media.stated = Some(if dice.roll(2) == 0 { Length::Estimated(stated) } else { Length::Exact(stated) });
        }
        if dice.roll(6) == 0 {
            media.stuck_at = Some(dice.roll(frames + 1));
        }
        media
    };

    let media = item(&mut dice);
    let id = studio.load(media.item(), true);
    known.push(Known { id, media });
    let mut next: Option<PlayingId> = None;

    for _ in 0..40 {
        let playing = studio.snapshot().playing;
        if playing == next {
            next = None;
        }
        match dice.roll(12) {
            0 => {
                let media = item(&mut dice);
                let id = studio.load(media.item(), dice.roll(4) > 0);
                known.push(Known { id, media });
                revoked.extend(next.take());
            }
            1..=4 => {
                if let Some(playing) = playing {
                    let media = item(&mut dice);
                    if let Ok(id) = studio.set_next(playing, media.item()) {
                        known.push(Known { id, media });
                        revoked.extend(next.replace(id));
                    }
                }
            }
            5 => {
                if let Some(playing) = playing
                    && studio.clear_next(playing).is_ok()
                {
                    revoked.extend(next.take());
                }
            }
            6 | 7 => {
                if let Some(playing) = playing {
                    let length = studio.snapshot().duration.unwrap_or_default().as_millis() as u64;
                    let to = Duration::from_millis(dice.roll(length + 100));
                    studio.seek(playing, to).unwrap();
                    let snapshot = studio.snapshot();
                    let expected = snapshot.duration.map_or(to, |length| to.min(length));
                    assert!(snapshot.playing != Some(playing) || snapshot.position == expected, "seed {seed}");
                }
            }
            8 => studio.pause(),
            9 | 10 => studio.play(),
            _ => match dice.roll(4) {
                0 => {
                    studio.unplug();
                    if dice.roll(2) == 0 && studio.desk.session.borrow().needs_output() {
                        studio.open_output();
                    }
                }
                1 => studio.stalled = !studio.stalled,
                2 => studio.opening_stalled = !studio.opening_stalled,
                _ => studio.stop(),
            },
        }
        // What the recorder was doing when the command came ends only now.
        if dice.roll(2) == 0 && !studio.stalled {
            studio.finish_record_steps(1);
        }
        for _ in 0..dice.roll(120) {
            studio.pass();
            check_position(&mut studio, &known, &revoked, seed);
        }
    }

    // Left to itself, it comes to an end.
    studio.stalled = false;
    studio.opening_stalled = false;
    studio.unstuck = true;
    studio.play();
    studio.pass_until(|studio| matches!(studio.phase(), Phase::Idle | Phase::Ended | Phase::Failed));
}

/// The frame that is heard is one of the current playing, at the position it is said to be at.
fn check_position(studio: &mut Studio, known: &[Known], revoked: &[PlayingId], seed: u64) {
    let snapshot = studio.snapshot();
    let Some(Heard::Frame(media, frame)) = studio.heard.last().copied() else { return };
    let time = studio.time();
    let playing =
        snapshot.playing.unwrap_or_else(|| panic!("seed {seed} at {time:?}: heard media {media} and nothing plays"));
    assert!(!revoked.contains(&playing), "seed {seed} at {time:?}: playing {playing:?} was taken back");
    let current = known.iter().find(|known| known.id == playing).unwrap();
    if snapshot.position.is_zero() {
        // The last frame of an item is heard, and the one that follows is the current one already.
        let is_last = |before: &Known| before.media.number == media && before.media.frames == frame + 1;
        assert!(known.iter().any(is_last), "seed {seed} at {time:?}: {playing:?} has not begun");
        return;
    }
    assert_eq!(current.media.number, media, "seed {seed} at {time:?}: the wrong item is heard");
    assert_eq!(duration_to_frames(snapshot.position, RATE), frame + 1, "seed {seed} at {time:?}");
}

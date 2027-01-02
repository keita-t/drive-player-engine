//! What holds whatever the listener does: long random sequences of commands and mishaps.

use std::mem;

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
#[derive(Clone, Copy, Debug)]
struct Known {
    id: PlayingId,
    media: TestMedia,
    /// The frame it begins with.
    start: u64,
}

impl Known {
    /// The first frame that cannot be heard any more.
    fn end(&self) -> u64 {
        // One that stumbles may fail anywhere.
        if self.media.unopenable || self.media.stumbles {
            return 0;
        }
        self.media.frames.min(self.media.broken_at.unwrap_or(u64::MAX))
    }

    /// The frame that an estimate leads to when it is to be this one.
    fn misled(&self, frame: u64) -> u64 {
        frame.checked_add_signed(self.media.misled.unwrap_or(0)).unwrap_or(frame).min(self.media.frames)
    }

    /// What the position is said to be at a frame.
    fn shown(&self, frame: u64, is_estimated: bool) -> u64 {
        let misled = self.media.misled.filter(|_| is_estimated).unwrap_or(0);
        if is_estimated { frame.saturating_add_signed(-misled).min(self.media.frames) } else { frame }
    }
}

/// **Someone who listens.** Whatever there is of an item is heard, in its order and to its end, before the next one begins,
/// unless a command says otherwise.
#[derive(Default)]
struct Listener {
    /// What has to come next: this frame of this playing, or something new.
    next: Option<(Known, u64)>,
    /// Or this frame of it, which an estimate may have led to.
    or: Option<u64>,
    /// How much was listened to.
    listened: usize,
}

impl Listener {
    fn listen(&mut self, heard: &[Heard], known: &[Known], about: &str) {
        for heard in &heard[mem::replace(&mut self.listened, heard.len())..] {
            let Heard::Frame(media, frame) = *heard else { continue };
            let or = self.or.take();
            let playing = match self.next {
                Some((playing, next)) if playing.media.number == media && (next == frame || or == Some(frame)) => {
                    playing
                }
                next => {
                    if let Some((before, next)) = next {
                        assert!(
                            next >= before.end() || or.is_some_and(|or| or >= before.end()),
                            "{about}: frame {next} of {before:?} is missing before {heard:?}"
                        );
                    }
                    let begun = known.iter().rev().find(|known| known.media.number == media).unwrap();
                    assert_eq!(frame, begun.start, "{about}: {begun:?} does not begin with its start");
                    *begun
                }
            };
            self.next = Some((playing, frame + 1));
        }
    }
}

/// Whatever happens, the position is what is heard. In parts, which run side by side.
macro_rules! whatever_happens {
    ($($name:ident: $rates:expr, $seeds:expr;)*) => {$(
        #[test]
        fn $name() {
            $seeds.for_each(|seed| run(seed, $rates));
        }
    )*};
}

/// The rates the media are in. Only in that of the output their frames can be told apart when they are heard.
const ONE_RATE: &[u32] = &[RATE];
const MANY_RATES: &[u32] = &[RATE, 11_025, 11_025, 44_100, 48_000];

whatever_happens! {
    the_position_is_what_is_heard_1: ONE_RATE, 0..100;
    the_position_is_what_is_heard_2: ONE_RATE, 100..200;
    the_position_is_what_is_heard_3: ONE_RATE, 200..300;
    the_position_is_what_is_heard_4: ONE_RATE, 300..400;
    time_goes_on_at_any_rate_1: MANY_RATES, 0..60;
    time_goes_on_at_any_rate_2: MANY_RATES, 60..120;
}

/// How far ahead the watcher looks.
const A_MOMENT: Duration = Duration::from_millis(1);

/// **Someone who watches the position.** While it is said to advance it does, by as much as time does; while it is not, it
/// stands still; and while something is said to be playing that does not last long.
#[derive(Default)]
struct Watcher {
    last: Option<Snapshot>,
    /// For how many periods nothing has moved, neither the position nor what the output has taken.
    still: usize,
    taken: u64,
    early: Duration,
    /// Whether to compare with the next moment. For the session that one is over then, so nobody can ask about this one.
    looks_ahead: bool,
}

impl Watcher {
    /// Compares with what a host would draw a moment after `now`, without asking again.
    fn look_ahead(studio: &mut Studio, now: &Snapshot, about: &str) {
        let then = studio.session(|session, time| session.snapshot(time + A_MOMENT));
        if then.playing == now.playing && then.phase == now.phase && then.advancing == now.advancing {
            let expected = if now.advancing { now.position + A_MOMENT } else { now.position };
            assert_eq!(then.position, expected, "{about}: a moment after {now:?}");
        }
    }

    fn watch(&mut self, studio: &mut Studio, about: &str) {
        let now = studio.snapshot();
        if self.looks_ahead {
            Self::look_ahead(studio, &now, about);
        }
        let last = self.last.replace(now.clone()).filter(|last| last.playing == now.playing);
        if last.is_none() {
            self.still = 0;
        }
        if let Some(last) = last {
            // When an estimate is put right the position jumps.
            let is_unbroken = studio.early == self.early
                && last.is_estimated == now.is_estimated
                && studio.is_undisturbed()
                && !studio.heard[studio.heard.len() - PERIOD_FRAMES..].contains(&Heard::Silence);
            if last.advancing && now.advancing && is_unbroken {
                assert_eq!(now.position - last.position, PERIOD, "{about}: it does not advance");
            }
            let taken = mem::replace(&mut self.taken, studio.taken());
            let moves =
                now.advancing || now.position != last.position || now.phase != last.phase || taken != self.taken;
            self.still = if moves { 0 } else { self.still + 1 };
        }
        self.early = studio.early;
        // The last that was taken is heard after as long as the output holds sound. While more comes in bits, with an
        // interruption after each, the position may wait for all of them.
        let patience = studio.latency_frames / PERIOD_FRAMES + 3;
        let is_playing = now.phase == Phase::Ready && now.play_requested;
        assert!(
            !is_playing || studio.stalled || studio.broken || self.still <= patience,
            "{about}: {now:?} stands still"
        );
        if !is_playing || studio.stalled || studio.broken {
            self.still = 0;
        }
    }
}

fn run(seed: u64, rates: &[u32]) {
    let can_tell = rates == ONE_RATE;
    let mut dice = Dice(seed);
    // What the output says about its time changes by a few milliseconds. Then the position is not exactly what is heard.
    let wavers = !can_tell && dice.roll(2) == 0;
    let latency = Duration::from_millis(dice.roll(25) * 10);
    // Within what the engine makes of a host's wishes, down to no buffer at all.
    let buffer = Duration::from_millis([100, 800, 5_000][dice.roll(3) as usize]);
    let config = Config {
        buffer,
        start_buffer: buffer / 2 * dice.roll(3) as u32 / 2,
        resume_buffer: buffer / 2 * dice.roll(3) as u32 / 2,
        ..Config::default()
    };
    let mut studio = Studio::with(latency, config);
    let mut known: Vec<Known> = Vec::new();
    // Playings that were said to follow, and then were not to.
    let mut revoked: Vec<PlayingId> = Vec::new();
    let mut number = 0;
    let mut item = |dice: &mut Dice| {
        number = number % MEDIA_NUMBERS + 1;
        let frames = [0, 1, 50, 800, 5_000, 10_000, 33_000, 83_000][dice.roll(8) as usize];
        let mut media = TestMedia::new(number, frames);
        media.rate = rates[dice.roll(rates.len() as u64) as usize];
        media.stumbles = dice.roll(10) == 0;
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
        if media.stated.is_none() && dice.roll(3) == 0 {
            let most = frames as i64 / 4;
            media.misled = Some([0, 1, -1, 400, -400, most, -most][dice.roll(7) as usize].clamp(-most, most));
        }
        // What a length that is not the real one makes of a start is another matter.
        let start = if media.stated.is_none() && dice.roll(6) == 0 { dice.roll(frames + 100) } else { 0 };
        let (item, at) = (media.item(), Duration::from_secs(start) / media.rate);
        let is_near = dice.roll(2) == 0;
        let item = if is_near { item.starting_near(at) } else { item.starting_at(at) };
        let begins = if start >= frames {
            0
        } else if is_near && media.misled.is_some() && start > CLOSE {
            start.checked_add_signed(media.misled.unwrap()).unwrap_or(start).min(frames)
        } else {
            start
        };
        (item, media, begins)
    };

    let (first, media, start) = item(&mut dice);
    let id = studio.load(first, true);
    known.push(Known { id, media, start });
    let mut next: Option<PlayingId> = None;
    let mut listener = Listener::default();
    let mut watcher = Watcher { looks_ahead: !can_tell, ..Watcher::default() };

    for _ in 0..40 {
        let playing = studio.snapshot().playing;
        if playing == next {
            next = None;
        }
        match dice.roll(12) {
            0 => {
                let (item, media, start) = item(&mut dice);
                let id = studio.load(item, dice.roll(4) > 0);
                known.push(Known { id, media, start });
                revoked.extend(next.take());
                listener.next = None;
            }
            1..=4 => {
                if let Some(playing) = playing {
                    let (item, media, start) = item(&mut dice);
                    if let Ok(id) = studio.set_next(playing, item) {
                        known.push(Known { id, media, start });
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
                    let is_near = dice.roll(2) == 0;
                    if !is_near {
                        studio.seek(playing, to).unwrap();
                        assert!(!studio.snapshot().is_estimated, "seed {seed}");
                    } else {
                        studio.seek_near(playing, to).unwrap();
                    }
                    let snapshot = studio.snapshot();
                    let expected = snapshot.duration.map_or(to, |length| to.min(length));
                    assert!(snapshot.playing != Some(playing) || snapshot.position == expected, "seed {seed}");
                    let current = *known.iter().find(|known| known.id == playing).unwrap();
                    let mut frame = duration_to_frames(expected, RATE);
                    if let (None, Some(Length::Exact(stated))) = (snapshot.info, current.media.stated) {
                        // Only the opening tells what is past the end.
                        frame = frame.min(stated);
                    }
                    listener.next = Some((current, frame));
                    listener.or = is_near.then(|| current.misled(frame));
                }
            }
            8 => studio.pause(),
            9 | 10 => studio.play(),
            _ => match dice.roll(6) {
                0 => {
                    let before = studio.snapshot();
                    let is_late = dice.roll(2) == 0;
                    if is_late {
                        studio.break_output();
                        studio.pass_time(PERIOD * dice.roll(30) as u32);
                    }
                    studio.unplug();
                    let after = studio.snapshot();
                    if !is_late {
                        assert_eq!(after.position, before.position, "seed {seed}: the output is lost");
                    }
                    // It goes on from where it says it is. That is not exactly where the listener was if there was an
                    // interruption just then, or if nobody saw to the output at once.
                    let current = known.iter().find(|known| Some(known.id) == after.playing);
                    let opened = current.filter(|_| after.info.is_some());
                    if opened.is_some() || after.playing != before.playing {
                        let counted = studio.desk.session.borrow().counted_position();
                        (listener.next, listener.or) = (None, None);
                        if let Some((opened, (position, is_estimated, is_there))) = opened.zip(counted) {
                            let frame = duration_to_frames(position, RATE);
                            let misled = opened.misled(frame);
                            // Once the reader has gone somewhere, it goes on from there and nowhere else.
                            listener.next = Some((*opened, if is_estimated && is_there { misled } else { frame }));
                            listener.or = (is_estimated && !is_there).then_some(misled);
                        }
                    }
                    if dice.roll(2) == 0 && studio.desk.session.borrow().needs_output() {
                        studio.open_output();
                    }
                }
                1 => studio.stalled = !studio.stalled,
                2 => studio.opening_stalled = !studio.opening_stalled,
                // Too slow more often than not, so that the sound comes in bits.
                3 => studio.recorder_pace = Some(10 + dice.roll(120)),
                4 => studio.recorder_pace = None,
                _ => {
                    studio.stop();
                    listener.next = None;
                }
            },
        }
        // What the recorder was doing when the command came ends only now.
        if dice.roll(2) == 0 && !studio.stalled {
            studio.finish_record_steps(1);
        }
        watcher.last = None;
        for _ in 0..dice.roll(120) {
            if wavers {
                studio.early = Duration::from_millis(dice.roll(6));
            }
            studio.pass();
            let about = format!("seed {seed} at {:?}", studio.time());
            if !wavers {
                check_what_is_heard(&studio, if can_tell { Duration::ZERO } else { A_MOMENT }, &about);
            }
            watcher.watch(&mut studio, &about);
            if can_tell {
                check_position(&mut studio, &known, &revoked, seed);
                listener.listen(&studio.heard, &known, &about);
            }
        }
    }

    // Left to itself, it comes to an end.
    studio.stalled = false;
    studio.opening_stalled = false;
    studio.unstuck = true;
    studio.recorder_pace = None;
    studio.play();
    studio.pass_until(|studio| matches!(studio.phase(), Phase::Idle | Phase::Ended | Phase::Failed));
    if !can_tell {
        return;
    }
    listener.listen(&studio.heard, &known, &format!("seed {seed} at the end"));
    if let Some((playing, next)) = listener.next {
        let is_over = next >= playing.end() || listener.or.is_some_and(|or| or >= playing.end());
        assert!(is_over, "seed {seed}: frame {next} of {playing:?} was never heard");
    }
}

/// The engine knows how much was heard. Before an interruption it may fall behind, by no more than what the output holds, and
/// it never is ahead.
fn check_what_is_heard(studio: &Studio, looked_ahead: Duration, about: &str) {
    let (Some(said), false) = (studio.said_to_be_heard(), studio.broken) else { return };
    let (heard, latency) = (studio.heard_to, studio.latency_frames.max(PERIOD_FRAMES));
    // If it was asked about a later time, and then playback was stopped, it has gone as far as that.
    assert!(
        said <= heard + duration_to_frames(looked_ahead, RATE),
        "{about}: {said} frames are said to be heard, and {heard} were"
    );
    assert!(
        heard.saturating_sub(said) <= latency as u64,
        "{about}: {said} frames are said to be heard, and {heard} were"
    );
    if studio.is_undisturbed() && looked_ahead.is_zero() {
        assert_eq!(said, heard, "{about}");
    }
}

/// The frame that is heard is one of the current playing, at the position it is said to be at.
fn check_position(studio: &mut Studio, known: &[Known], revoked: &[PlayingId], seed: u64) {
    let snapshot = studio.snapshot();
    let Some(Heard::Frame(media, frame)) = studio.heard.last().copied() else { return };
    if !studio.is_undisturbed() {
        return;
    }
    let time = studio.time();
    let playing =
        snapshot.playing.unwrap_or_else(|| panic!("seed {seed} at {time:?}: heard media {media} and nothing plays"));
    assert!(!revoked.contains(&playing), "seed {seed} at {time:?}: playing {playing:?} was taken back");
    let current = known.iter().find(|known| known.id == playing).unwrap();
    let position = duration_to_frames(snapshot.position, RATE);
    if current.media.number != media {
        // The last frame of an item is heard, and the one that follows is the current one already.
        let is_last = |before: &Known| before.media.number == media && frame + 1 >= before.end();
        assert!(known.iter().any(is_last), "seed {seed} at {time:?}: media {media} is heard, and not {playing:?}");
        // Before it is open nobody knows whether it reaches as far as the start it was given.
        if snapshot.info.is_some() {
            let start = current.shown(current.start, snapshot.is_estimated);
            assert_eq!(position, start, "seed {seed} at {time:?}: {playing:?} has not begun");
        }
        return;
    }
    assert_eq!(position, current.shown(frame + 1, snapshot.is_estimated), "seed {seed} at {time:?}");
}

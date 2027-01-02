//! **The recorder**: decodes one item after the other and writes them onto the tape, each from the frame on which the
//! one before it ends.
//!
//! What is written may still be taken back. The listener can change what comes next while its first seconds already
//! follow the current item on the tape. So at the end of every item the recorder keeps a *seam*: the state of the
//! conversion just before anything that follows had a part in it. Whatever comes to follow the item, and however often
//! that changes, is written from there.
//!
//! At another rate the last frames of an item depend on the first ones of what follows it, and bytes may be a long time
//! coming. So a [`Voice`] brings its first moments along. Two items are joined without waiting for anything.

use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use crate::{
    convert::Converter,
    media::{Aim, AudioReader, Landing, Length, MediaError, MediaInfo, PcmBlock, Seeking},
    mix::Mixer,
    output::StreamSpec,
    session::PlayingId,
    tape::{Cut, Edition, TapeWriter, WasCut},
    time::{duration_to_frames, frames_to_duration},
};

/// How much of its sound a voice has read before it is anyone's turn. The conversion looks ahead by 36 frames of the lower of
/// the two rates, which is less than this for any rate there is.
pub(crate) const FIRST_MOMENTS: Duration = Duration::from_millis(10);

/// How a voice gets to the frame its sound is to begin with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    /// The listener wants to go there.
    Seek(Aim),
    /// It was there before, and goes on from it. This is the number the frame had then ([`AudioReader::resume`]).
    Resume,
}

/// The opened media of one playing.
pub(crate) struct Voice {
    pub id: PlayingId,
    reader: Box<dyn AudioReader>,
    /// The frame of the media its sound on the tape begins with, and how to get there.
    start: u64,
    way: Way,
    /// Whether the frames are counted from an estimate.
    is_estimated: bool,
    /// The next frame to be read.
    at: u64,
    /// What was read ahead of that, and how it went on after it, unless that is still to be seen.
    first: VecDeque<PcmBlock>,
    then: Option<Result<bool, MediaError>>,
}

impl Voice {
    /// The playing of `reader` from `start` on, or from its head when it does not reach that far.
    pub fn new(id: PlayingId, mut reader: Box<dyn AudioReader>, start: Duration, aim: Aim) -> Result<Self, MediaError> {
        let info = reader.info();
        let wanted = duration_to_frames(start, info.sample_rate);
        let mut landing = Landing { frame: 0, is_estimated: false };
        // An estimate does not tell. Then only going there does.
        if wanted > 0 && !matches!(info.length, Length::Exact(length) if wanted >= length) {
            landing = seek(&mut *reader, wanted, aim)?;
            // That an estimate led past the end does not say that the start lies there.
            if landing.frame < wanted && !landing.is_estimated {
                landing.frame = reader.seek(0)?;
            }
        }
        let (Landing { frame: start, is_estimated }, way) = (landing, Way::Resume);
        let mut voice = Self { id, reader, start, way, is_estimated, at: start, first: VecDeque::new(), then: None };
        voice.read_first_moments();
        Ok(voice)
    }

    /// Nothing that goes wrong here matters before the sound comes to that place.
    fn read_first_moments(&mut self) {
        let enough = duration_to_frames(FIRST_MOMENTS, self.info().sample_rate) as usize * self.info().speakers.len();
        let mut samples = 0;
        while samples < enough && self.then.is_none() {
            let mut block = PcmBlock::default();
            match self.reader.read(&mut block) {
                Ok(true) => {
                    samples += block.samples.len();
                    self.first.push_back(block);
                }
                end => self.then = Some(end),
            }
        }
    }

    /// What is known to go wrong within its first moments.
    pub fn take_failure(&mut self) -> Option<MediaError> {
        self.then.take_if(|then| then.is_err())?.err()
    }

    /// As [`AudioReader::read`].
    fn read(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError> {
        if let Some(first) = self.first.pop_front() {
            *block = first;
            return Ok(true);
        }
        self.then.take().unwrap_or_else(|| self.reader.read(block))
    }

    /// Goes to its start, or to the end of the media if that comes before it, and then that is how long it is.
    fn rewind(&mut self) -> Result<(), MediaError> {
        self.first.clear();
        self.then = None;
        let (is_estimated, reader) = (self.is_estimated, &mut *self.reader);
        let landing = match self.way {
            Way::Seek(aim) => seek(reader, self.start, aim)?,
            Way::Resume => Landing { frame: reader.resume(self.start)?, is_estimated },
        };
        self.start = landing.frame;
        self.is_estimated = landing.is_estimated;
        self.at = self.start;
        Ok(())
    }

    /// Whether the position its sound begins at is only about right.
    pub fn is_estimated(&self) -> bool {
        self.is_estimated
    }

    pub fn info(&self) -> &MediaInfo {
        self.reader.info()
    }

    /// The position its sound begins at.
    pub fn start(&self) -> Duration {
        frames_to_duration(self.start, self.info().sample_rate)
    }

    /// Lets its sound begin at `start`. The reader follows when it is next to be written.
    pub fn start_at(&mut self, start: Duration, way: Way) {
        self.start = duration_to_frames(start, self.info().sample_rate);
        self.way = way;
    }

    /// Whether the reader has to go somewhere for the sound to begin where it should. To one who seeks, a number that was counted from
    /// an estimate does not say that it is there.
    fn is_elsewhere(&self) -> bool {
        self.at != self.start || self.is_estimated && self.way != Way::Resume
    }
}

/// Has `reader` go to `frame`.
fn seek(reader: &mut dyn AudioReader, frame: u64, aim: Aim) -> Result<Landing, MediaError> {
    match aim {
        Aim::Exact => reader.seek(frame).map(|frame| Landing { frame, is_estimated: false }),
        Aim::Near => reader.seek_near(frame),
    }
}

/// What the session tells the recorder to do.
///
/// Orders are carried out one after the other, and the session does not wait for it: it may already have answered a
/// question of the recorder's ([`Director::written`]) on the grounds of orders that have not arrived. So an order that
/// could meet something newer than itself names what it is about.
pub(crate) enum Order {
    /// Write on this tape from now on. An order that says what follows.
    Attach {
        tape: TapeWriter,
        spec: StreamSpec,
    },
    /// Write this voice, in place of everything there was.
    Load {
        voice: Voice,
        cut: Cut,
    },
    /// Write the current voice from another position, and let go of the one after it.
    Seek {
        to: Duration,
        way: Way,
        cut: Cut,
    },
    /// The current voice has been written to its end, and this one follows it. `cut` is at the seam, or wherever the output
    /// is in what depends on it.
    Join {
        voice: Voice,
        cut: Cut,
    },
    /// The next voice, `id`, does not follow after all. What was written of it is cut off, likewise.
    Unjoin {
        id: PlayingId,
        cut: Cut,
    },
    /// The voice before `to` has been heard to its end, and `to` is the current one now.
    Advance {
        to: PlayingId,
    },
    /// Let go of everything.
    Clear,
    Quit,
}

/// The orders on their way to the recorder, and what it sleeps on.
#[derive(Default)]
pub(crate) struct Orders {
    state: Mutex<OrdersState>,
    changed: Condvar,
}

#[derive(Default)]
struct OrdersState {
    queue: VecDeque<Order>,
    /// Whether the output is taking sound, so that the tape empties as time goes by.
    draining: bool,
}

impl Orders {
    pub fn push(&self, order: Order) {
        self.lock().queue.push_back(order);
        self.changed.notify_one();
    }

    pub fn take(&self) -> Option<Order> {
        self.lock().queue.pop_front()
    }

    /// Says whether the output is taking sound.
    pub fn set_draining(&self, draining: bool) {
        self.lock().draining = draining;
        self.changed.notify_one();
    }

    /// Sleeps until there is an order, or, when the tape is full, until an output that is taking sound has taken enough
    /// of it (`full`). While none is taken the tape stays full, and nobody wakes up to look.
    pub fn wait(&self, full: Option<Duration>) {
        let mut state = self.lock();
        while state.queue.is_empty() {
            match full {
                Some(time) if state.draining => {
                    drop(self.changed.wait_timeout(state, time));
                    return;
                }
                _ => state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner),
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, OrdersState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A voice has been written to its end.
#[derive(Debug)]
pub(crate) struct Written {
    pub id: PlayingId,
    /// The edition of the tape it was written on.
    pub edition: Edition,
    /// The first tape frame that depends on what follows it.
    pub seam: u64,
    /// The first tape frame that is not its own.
    pub until: u64,
    /// The position in the media its sound ends at.
    pub end: Duration,
    /// Why it ends there, if that is not where the media ends.
    pub failure: Option<MediaError>,
}

/// A voice has gone to where it begins.
#[derive(Debug)]
pub(crate) struct Landed {
    pub id: PlayingId,
    /// The edition of the tape it is going to be written on.
    pub edition: Edition,
    /// Whether it is only about there.
    pub is_estimated: bool,
    /// What a seek has to read, as this one has shown.
    pub seeking: Seeking,
}

/// What follows a voice that has been written to its end.
pub(crate) enum Cue {
    /// This one.
    Next(Voice),
    /// Nothing, as far as is known.
    Silence,
    /// The tape was cut in the meantime. The order that says how to go on is on its way.
    WasCut,
}

/// Who knows what comes next: the session.
pub(crate) trait Director {
    /// Says how a voice has come to where it begins, before any of its sound is on the tape.
    fn landed(&self, landed: Landed);

    /// Says that a voice has been written to its end, and asks what follows. From here on that may be on the tape.
    fn written(&self, written: Written) -> Cue;
}

/// What a [`Recorder::step`] came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// There may be more to do.
    Worked,
    /// The tape is full. It is half empty after this much more sound.
    Full(Duration),
    /// There is nothing to do before the next order.
    Idle,
}

/// The state of the conversion where a voice ends.
struct Seam {
    frame: u64,
    converter: Converter,
}

/// A voice on, or on its way to, the tape.
struct Part {
    voice: Voice,
    mixer: Mixer,
    /// Where it ends, once it is written to its end.
    seam: Option<Seam>,
    /// The voice has to be rewound before it can be read: its reader is somewhere else, or nobody knows where, because it
    /// failed.
    astray: bool,
    /// Whether the session knows how it has come to where it begins.
    is_told: bool,
}

impl Part {
    fn new(voice: Voice) -> Self {
        Self { voice, mixer: Mixer::Pass, seam: None, astray: false, is_told: false }
    }

    /// Gets ready to be written from its start.
    fn rewind(&mut self, channels: usize) {
        self.mixer = Mixer::new(&self.voice.info().speakers, channels);
        self.seam = None;
        self.astray |= self.voice.is_elsewhere();
        self.is_told = false;
        self.voice.at = self.voice.start;
    }

    /// Has the reader go to where the voice begins, if it is somewhere else. Says whether that is news to the session.
    fn find_beginning(&mut self) -> Result<bool, MediaError> {
        if self.astray {
            self.voice.rewind()?;
            self.astray = false;
        }
        Ok(!std::mem::replace(&mut self.is_told, true))
    }

    /// As [`AudioReader::read`], from where the voice begins.
    fn read(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError> {
        let more = self.voice.read(block);
        self.astray = more.is_err();
        if let Ok(true) = more {
            self.voice.at += (block.samples.len() / self.voice.info().speakers.len()) as u64;
        }
        more
    }
}

/// The tape the recorder writes on, and the conversion to its form.
struct Desk {
    tape: TapeWriter,
    spec: StreamSpec,
    converter: Converter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    Current,
    Next,
}

#[derive(Default)]
pub(crate) struct Recorder {
    desk: Option<Desk>,
    current: Option<Part>,
    next: Option<Part>,
    /// Who is being written.
    turn: Option<Turn>,
    block: PcmBlock,
    mixed: Vec<f32>,
    /// Sound in the output's form that is still to go onto the tape, from the sample `done` on.
    ready: Vec<f32>,
    done: usize,
    /// How many more samples of it the output has taken already, as they were before what follows an item changed.
    taken: usize,
}

impl Recorder {
    /// Does the next small piece of work.
    pub fn step(&mut self, director: &impl Director) -> Step {
        if self.done < self.ready.len() {
            return self.write();
        }
        let (Some(desk), Some(turn)) = (&mut self.desk, self.turn) else { return Step::Idle };
        let part = match turn {
            Turn::Current => &mut self.current,
            Turn::Next => &mut self.next,
        };
        let Some(part) = part else { return Step::Idle };
        let channels = usize::from(desk.spec.channels);
        let found = part.find_beginning();
        if matches!(found, Ok(true)) {
            let (id, is_estimated, seeking) = (part.voice.id, part.voice.is_estimated(), part.voice.info().seeking);
            director.landed(Landed { id, edition: desk.tape.edition(), is_estimated, seeking });
        }
        let failure = match found.and_then(|_| part.read(&mut self.block)) {
            Ok(true) => {
                desk.converter.push(part.mixer.mix(&self.block.samples, &mut self.mixed), &mut self.ready);
                return Step::Worked;
            }
            Ok(false) => None,
            Err(failure) => Some(failure),
        };

        // Everything before this is on the tape, since nothing is read before that.
        let frame = desk.tape.end() - (self.taken / channels) as u64;
        let seam = Seam { frame, converter: desk.converter.clone() };
        let cue = director.written(Written {
            id: part.voice.id,
            edition: desk.tape.edition(),
            seam: seam.frame,
            until: seam.frame + desk.converter.owed() as u64,
            end: frames_to_duration(part.voice.at, part.voice.info().sample_rate),
            failure,
        });
        part.seam = Some(seam);
        if matches!(cue, Cue::Next(_)) && turn == Turn::Next {
            // Something follows the next voice: then that is the current one already, and the order is on its way.
            self.advance();
        }
        match cue {
            Cue::Next(voice) => {
                self.next = Some(Part::new(voice));
                self.begin(Turn::Next);
            }
            Cue::Silence => {
                self.end_signal();
                self.turn = None;
            }
            Cue::WasCut => self.turn = None,
        }
        Step::Worked
    }

    /// Puts what is ready onto the tape.
    fn write(&mut self) -> Step {
        let Some(desk) = &mut self.desk else { return Step::Idle };
        let taken = self.taken.min(self.ready.len() - self.done);
        self.taken -= taken;
        self.done += taken;
        match desk.tape.write(&self.ready[self.done..]) {
            Ok(frames) => {
                self.done += frames * usize::from(desk.spec.channels);
                if self.done < self.ready.len() {
                    let more_than_half = desk.tape.unread().saturating_sub(desk.tape.capacity() / 2);
                    return Step::Full(frames_to_duration(more_than_half as u64, desk.spec.sample_rate));
                }
                self.ready.clear();
                self.done = 0;
                Step::Worked
            }
            Err(WasCut) => {
                self.discard();
                Step::Idle
            }
        }
    }

    /// The playing whose bytes the next step asks for, if it asks for any.
    #[cfg(test)]
    pub fn is_about_to_read(&mut self) -> Option<PlayingId> {
        let part = match self.turn? {
            Turn::Current => self.current.as_ref()?,
            Turn::Next => self.next.as_ref()?,
        };
        let has_some = part.astray || !part.voice.first.is_empty() || part.voice.then.is_some();
        (self.done == self.ready.len() && !has_some).then_some(part.voice.id)
    }

    pub fn obey(&mut self, order: Order) {
        match order {
            Order::Attach { tape, spec } => {
                self.discard();
                self.desk = Some(Desk { tape, spec, converter: Converter::new(spec) });
            }
            Order::Load { voice, cut } => {
                self.start_over(cut);
                self.current = Some(Part::new(voice));
                self.next = None;
                self.begin(Turn::Current);
            }
            Order::Seek { to, way, cut } => {
                self.start_over(cut);
                self.next = None;
                if let Some(current) = &mut self.current {
                    current.voice.start_at(to, way);
                    self.begin(Turn::Current);
                }
            }
            Order::Join { voice, cut } => {
                self.return_to_seam(cut);
                self.next = Some(Part::new(voice));
                self.begin(Turn::Next);
            }
            Order::Unjoin { id, cut } => {
                self.return_to_seam(cut);
                self.end_signal();
                self.next.take_if(|next| next.voice.id == id);
            }
            Order::Advance { to } => {
                if self.next.as_ref().is_some_and(|next| next.voice.id == to) {
                    self.advance();
                }
            }
            Order::Clear => {
                self.discard();
                self.current = None;
                self.next = None;
            }
            Order::Quit => {}
        }
    }

    /// Makes the next voice the current one.
    fn advance(&mut self) {
        self.current = self.next.take();
        self.turn = self.turn.map(|_| Turn::Current);
    }

    /// Begins to write a voice after what has been written so far.
    fn begin(&mut self, turn: Turn) {
        let part = match turn {
            Turn::Current => &mut self.current,
            Turn::Next => &mut self.next,
        };
        if let (Some(desk), Some(part)) = (&mut self.desk, part) {
            part.rewind(usize::from(desk.spec.channels));
            desk.converter.follow_with(part.voice.info().sample_rate, &mut self.ready);
            self.turn = Some(turn);
        }
    }

    /// Lets what has been converted so far fade into silence.
    fn end_signal(&mut self) {
        if let Some(desk) = &mut self.desk {
            desk.converter.finish(&mut self.ready);
        }
    }

    /// Forgets what is not on the tape yet, and writes nobody.
    fn discard(&mut self) {
        self.ready.clear();
        self.done = 0;
        self.taken = 0;
        self.turn = None;
    }

    /// Goes on at `cut` with nothing of what was there before.
    fn start_over(&mut self, cut: Cut) {
        self.discard();
        if let Some(desk) = &mut self.desk {
            desk.tape.resume(cut);
            desk.converter.reset();
        }
    }

    /// Goes on at `cut`, where the current voice ends, as if nothing had followed it yet.
    ///
    /// The output may have taken some of the frames between the seam and the end of the voice. Those cannot be changed any
    /// more, but they are converted once more, since the ones after them come out of the same state.
    fn return_to_seam(&mut self, cut: Cut) {
        self.start_over(cut);
        if let (Some(desk), Some(seam)) = (&mut self.desk, self.current.as_ref().and_then(|current| current.seam.as_ref()))
            // If it has taken all of them, what follows begins anew.
            && cut.frame < seam.frame + seam.converter.owed() as u64
        {
            self.taken = (cut.frame - seam.frame) as usize * usize::from(desk.spec.channels);
            desk.converter = seam.converter.clone();
        }
    }
}

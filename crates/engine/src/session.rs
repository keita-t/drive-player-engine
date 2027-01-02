//! **The session**: what is playing, what comes next, and every decision about it.
//!
//! All of it is one value behind one lock, and none of its methods waits for anything. The host's calls are carried out
//! on it before they return, so whatever the host asks next, it is answered as of after the call. What takes time is
//! left to others: [`Order`]s go to the recorder, and the control thread picks up the rest ([`Session::device_step`],
//! [`Session::take_opens`], [`Session::take_events`]).
//!
//! Nothing here is told that an item ended, began or ran dry. It follows from how far the tape has been heard.

use std::{
    any::Any,
    fmt, mem,
    num::NonZeroU64,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use crate::{
    clock::{HeardClock, PlayHead},
    engine::Config,
    media::{Aim, ByteSource, Item, Length, MediaError, MediaInfo, Seeking},
    output::{OutputError, StreamSpec},
    recorder::{Cue, Landed, Order, Orders, Voice, Way, Written},
    tape::{Cut, Edition, TapeEditor, TapeWriter},
    time::{duration_to_frames, frames_to_duration},
};

/// The session looks again no sooner than this, even for something that should have happened by now: an output that does
/// not take sound when it said it would must not keep a thread spinning.
const SHORTEST_WAIT: Duration = Duration::from_millis(10);

/// How long the output runs on after the last sound. When that has been heard is the output's own estimate, and a stream
/// that is stopped a few milliseconds early swallows the end of it.
const LINGER: Duration = Duration::from_millis(500);

/// **One playing of one item.**
///
/// The same item played again, by a repeat or because it is in a list twice, is another playing. Commands and events
/// that are about a playing name it, so that neither can be taken for another one's when items follow each other while
/// they are on their way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlayingId(NonZeroU64);

impl PlayingId {
    /// The playing that `id` was [got](Self::get) from.
    pub fn new(id: NonZeroU64) -> Self {
        Self(id)
    }

    /// The number that stands for it where only numbers can be passed. None is used twice by one engine.
    pub fn get(self) -> NonZeroU64 {
        self.0
    }
}

/// The command was about a playing that is not the current one, or not any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotCurrent;

impl fmt::Display for NotCurrent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the playing is not the current one")
    }
}

impl std::error::Error for NotCurrent {}

/// What state the current playing is in. Whether it is heard also depends on
/// [`play_requested`](Snapshot::play_requested).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// There is none.
    Idle,
    /// It cannot be heard yet, or not for the moment: it is being opened, or its bytes do not come as fast as it plays.
    Buffering,
    /// It can be heard.
    Ready,
    /// It has been heard to its end, and nothing followed it.
    Ended,
    /// It cannot go on. [Seeking](crate::Engine::seek) tries again.
    Failed,
}

/// Why a playing failed.
#[derive(Clone, Debug)]
pub enum PlaybackError {
    /// Its media cannot be played, or not any further.
    Media(Arc<MediaError>),
    /// There is no output to play it on.
    Output(Arc<OutputError>),
}

impl fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Media(error) => error.fmt(f),
            Self::Output(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for PlaybackError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Media(error) => Some(&**error),
            Self::Output(error) => Some(&**error),
        }
    }
}

/// **Something that happened**, told to the host in order.
///
/// Where a playing is is not among them, since it changes all the time: [`Engine::snapshot`](crate::Engine::snapshot)
/// says it whenever someone wants to know.
#[derive(Clone, Debug)]
pub enum Event {
    /// The media of a playing has been opened, the current one's or the next one's. Once more when it had to be opened again:
    /// after a failure, and for the next one after a seek that came when its sound was being prepared already.
    Opened {
        /// Whose media it is.
        playing: PlayingId,
        /// What it is, as far as the opening has shown.
        info: Arc<MediaInfo>,
    },
    /// The first sound of a playing is being heard. Once per playing.
    Started {
        /// The playing that is the current one now.
        playing: PlayingId,
    },
    /// The last sound of a playing has been heard. If another one was to follow, that one's
    /// [`Started`](Self::Started) comes right after.
    Ended {
        /// The playing that is over.
        playing: PlayingId,
    },
    /// A playing cannot go on: the current one, after everything there was of it has been heard, or the one that was to
    /// come next, which then does not come. That is told as soon as it is known, so that something else can come instead.
    Failed {
        /// The playing that failed.
        playing: PlayingId,
        /// Why.
        error: PlaybackError,
    },
    /// The state changed.
    StateChanged {
        /// As in [`Snapshot::phase`].
        phase: Phase,
        /// As in [`Snapshot::play_requested`].
        play_requested: bool,
    },
}

/// **Where playback is**, at one moment.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// The moment.
    pub taken_at: Instant,
    /// The current playing.
    pub playing: Option<PlayingId>,
    /// The state it is in.
    pub phase: Phase,
    /// Whether it is to be heard whenever it can be: between a [`play`](crate::Engine::play) and a
    /// [`pause`](crate::Engine::pause).
    pub play_requested: bool,
    /// The position in the media that was heard at that moment. After a seek it is the target until sound comes from
    /// there.
    pub position: Duration,
    /// Whether that is only about right, since playback went there by an [estimate](crate::Aim::Near). Then it runs on from that, as
    /// wrong as it was at first, and is put right when the last of the media has been prepared, if that has stated how long it
    /// is. That can also take it back. A host that draws the position by itself looks here again once in a while.
    pub is_estimated: bool,
    /// Whether the position moves on from here with real time: sound of the current playing is being heard right now, and not
    /// only about to be. While it does, a host that draws it need not ask again.
    pub advancing: bool,
    /// The position up to which the sound is ready to be heard, whatever happens to the bytes.
    pub buffered: Duration,
    /// How long the media is, as far as is known.
    pub duration: Option<Duration>,
    /// What the media is, once it was opened. If a seek has shown that the next one has to read more or less than was thought, it
    /// says so from then on.
    pub info: Option<Arc<MediaInfo>>,
}

/// The way to end whatever the bytes of a playing are still doing, whether they have been asked for yet or not. Each
/// opening has its own.
#[derive(Clone, Default)]
pub(crate) struct Cancel(Arc<Mutex<CancelState>>);

#[derive(Default)]
struct CancelState {
    cancelled: bool,
    bytes: Option<Arc<dyn ByteSource>>,
}

impl Cancel {
    /// Whether the two are of the same opening.
    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// These are the playing's bytes. `false` if it is not wanted any more.
    pub fn watch(&self, bytes: &Arc<dyn ByteSource>) -> bool {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.bytes = Some(bytes.clone());
        !state.cancelled
    }

    fn cancel(&self) {
        let bytes = {
            let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            state.cancelled = true;
            state.bytes.take()
        };
        if let Some(bytes) = bytes {
            bytes.cancel();
        }
    }
}

/// A media that is to be opened. [`Session::opened`] takes the outcome.
pub(crate) struct Open {
    pub id: PlayingId,
    pub item: Item,
    pub cancel: Cancel,
}

enum Stage {
    /// Not open, and nobody is opening it.
    Closed,
    Opening,
    /// Open, and waiting for its turn on the tape.
    Open(Voice),
    /// With the recorder.
    Recording,
}

/// Where the sound of a playing ends on the tape. The recorder may still have the last of it to write, for which it needs no
/// more bytes.
struct End {
    seam: u64,
    until: u64,
    failure: Option<Arc<MediaError>>,
}

/// One playing, as far as it has come.
struct Track {
    id: PlayingId,
    item: Item,
    cancel: Cancel,
    stage: Stage,
    info: Option<Arc<MediaInfo>>,
    /// How long it is: as stated, and as counted once it has been written to its end.
    length: Option<Duration>,
    /// Whether that is its length, and not an estimate that it may outlast.
    length_is_exact: bool,
    /// The position its sound on the tape begins with, as the reader counts, and how the reader gets there.
    entry: Duration,
    way: Way,
    /// Whether the reader counts from an estimate. Then where it came to the end, once it has: as the media says how long it is, that
    /// shows how far off all positions were.
    is_estimated: bool,
    counted: Option<Duration>,
    /// Whether that was chosen after the item was given, so that the item's own start does not count any more.
    sought: bool,
    /// The tape frame its sound begins on, once that is settled.
    from: Option<u64>,
    /// Where its sound ends, once it has been written that far.
    end: Option<End>,
    started: bool,
}

impl Track {
    fn new(id: PlayingId, item: Item) -> Self {
        let mut track = Self {
            id,
            entry: item.start,
            way: Way::Seek(item.aim),
            is_estimated: false,
            counted: None,
            item,
            cancel: Cancel::default(),
            stage: Stage::Closed,
            info: None,
            length: None,
            length_is_exact: false,
            sought: false,
            from: None,
            end: None,
            started: false,
        };
        track.is_estimated = track.may_be_estimated();
        track
    }

    /// Whether its entry will only be about right, for all that is known before anyone went there.
    fn may_be_estimated(&self) -> bool {
        let can_be = |info: &Arc<MediaInfo>| matches!(info.seeking, Seeking::ReadThrough { estimate: Some(_) });
        self.way == Way::Seek(Aim::Near) && !self.entry.is_zero() && self.info.as_ref().is_none_or(can_be)
    }

    fn open(&mut self) -> Open {
        self.cancel = Cancel::default();
        self.stage = Stage::Opening;
        Open { id: self.id, item: self.item.clone(), cancel: self.cancel.clone() }
    }

    /// The same playing with nothing open, and to begin as it was to at first.
    fn closed(&self) -> Self {
        let mut track = Self::new(self.id, self.item.clone());
        track.info = self.info.clone();
        track.length = self.length;
        track.length_is_exact = self.length_is_exact;
        track
    }

    /// As [`closed`](Self::closed), but to begin at `position`, which is where it is as far as it is shown.
    fn closed_at(&self, position: Duration) -> Self {
        let mut track = self.closed();
        track.entry = self.shown(position);
        track.is_estimated = self.is_estimated && self.counted.is_none();
        track.sought = true;
        track.started = self.started;
        track
    }

    /// The position in the media that lies on tape frame `frame`, as the reader counts. That is where to go on from.
    fn position(&self, frame: u64, rate: u32) -> Duration {
        let Some(from) = self.from else { return self.entry };
        let until = self.end.as_ref().map_or(u64::MAX, |end| end.until);
        let position = self.entry + frames_to_duration(frame.min(until).saturating_sub(from), rate);
        // Once it is counted, the length also holds for an entry that turned out to lie past it. Until then it is only what
        // the media states, and what can be heard is there whatever that is.
        let is_counted = !self.is_estimated && self.end.as_ref().is_some_and(|end| end.failure.is_none());
        if is_counted { self.within(position) } else { position }
    }

    /// What is said of a `position` that the reader has counted: if from an estimate, with what is known about that.
    fn shown(&self, position: Duration) -> Duration {
        match (self.is_estimated, self.counted, self.length) {
            (true, Some(counted), Some(length)) => self.within((position + length).saturating_sub(counted)),
            (true, ..) => self.within(position),
            _ => position,
        }
    }

    /// `position`, or the end of the media if that is known to come before it.
    fn within(&self, position: Duration) -> Duration {
        self.length.filter(|_| self.length_is_exact).map_or(position, |length| position.min(length))
    }
}

/// Whoever drops a track does not want to hear it any more. That calls the host's bytes, so a session
/// [retires](Session::retire) its tracks instead.
impl Drop for Track {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// The open tape and the output that plays it.
struct Deck {
    spec: StreamSpec,
    tape: TapeEditor,
    /// Whether the output may take from the tape.
    open: bool,
    clock: Arc<HeardClock>,
    head: PlayHead,
    /// The latest cut: what the recorder writes now.
    cut: Cut,
}

/// What the control thread is to do with the output's stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeviceStep {
    Start,
    Stop,
    Flush,
}

pub(crate) struct Session {
    config: Config,
    orders: Arc<Orders>,
    phase: Phase,
    play_requested: bool,
    current: Option<Track>,
    next: Option<Track>,
    deck: Option<Deck>,
    /// The latest edition of the last tape there was before this one.
    last_edition: Edition,
    /// How much sound ends the buffering, on top of what the output takes as it starts.
    enough: Duration,
    /// Whether the output holds sound that is not wanted any more.
    stale: bool,
    /// Whether sound is being heard, or about to.
    sounding: bool,
    /// Until when the output runs on after the last sound.
    linger: Option<Instant>,
    opens: Vec<Open>,
    events: Vec<Event>,
    /// What nobody needs any more ([`Session::take_retired`]).
    retired: Vec<Box<dyn Any + Send>>,
    /// The state as the host knows it.
    told: (Phase, bool),
}

impl Session {
    pub fn new(config: Config, orders: Arc<Orders>) -> Self {
        Self {
            config,
            orders,
            phase: Phase::Idle,
            play_requested: false,
            current: None,
            next: None,
            deck: None,
            last_edition: Edition::default(),
            enough: Duration::ZERO,
            stale: false,
            sounding: false,
            linger: None,
            opens: Vec::new(),
            events: Vec::new(),
            retired: Vec::new(),
            told: (Phase::Idle, false),
        }
    }

    // The host's commands.

    pub fn load(&mut self, id: PlayingId, item: Item, play: bool, now: Instant) {
        self.tick(now);
        self.replace_current(Track::new(id, item));
        self.play_requested = play;
        self.tick(now);
    }

    pub fn stop(&mut self, now: Instant) {
        self.tick(now);
        let gone = (self.current.take(), self.next.take());
        self.retire(gone);
        self.orders.push(Order::Clear);
        self.cut_everything();
        self.phase = Phase::Idle;
        self.play_requested = false;
        self.tick(now);
    }

    pub fn set_next(&mut self, after: PlayingId, id: PlayingId, item: Item, now: Instant) -> Result<(), NotCurrent> {
        self.tick(now);
        let is_current = self.current(after).is_ok();
        if !is_current || self.revoke_next().is_err() {
            self.retire(item);
            return Err(NotCurrent);
        }
        if self.phase == Phase::Ended {
            self.replace_current(Track::new(id, item));
        } else {
            self.next = Some(Track::new(id, item));
        }
        self.tick(now);
        Ok(())
    }

    pub fn clear_next(&mut self, after: PlayingId, now: Instant) -> Result<(), NotCurrent> {
        self.tick(now);
        self.current(after)?;
        self.revoke_next()?;
        self.tick(now);
        Ok(())
    }

    pub fn seek(&mut self, playing: PlayingId, to: Duration, aim: Aim, now: Instant) -> Result<(), NotCurrent> {
        self.tick(now);
        let current = self.current(playing)?;
        current.entry = current.within(to);
        current.way = Way::Seek(aim);
        current.counted = None;
        current.is_estimated = current.may_be_estimated();
        current.sought = true;
        let (to, way) = (current.entry, current.way);
        self.start_over();
        let (Some(current), cut) = (&mut self.current, self.deck.as_ref().map(|deck| deck.cut)) else { return Ok(()) };
        match (&mut current.stage, cut) {
            (Stage::Recording, Some(cut)) => self.orders.push(Order::Seek { to, way, cut }),
            (Stage::Open(voice), _) => voice.start_at(to, way),
            // `attach` and `opened` go by the entry.
            (Stage::Recording | Stage::Opening, _) => {}
            // It had failed. The recorder lets go of everything when it gets the new voice.
            (Stage::Closed, _) => self.opens.push(current.open()),
        }
        self.tick(now);
        Ok(())
    }

    pub fn play(&mut self, now: Instant) {
        self.tick(now);
        self.play_requested = true;
        self.tick(now);
    }

    pub fn pause(&mut self, now: Instant) {
        self.tick(now);
        self.play_requested = false;
        self.tick(now);
    }

    pub fn snapshot(&mut self, now: Instant) -> Snapshot {
        self.tick(now);
        let current = self.current.as_ref();
        let at = |frame: fn(&Deck) -> u64| {
            let Some(current) = current else { return Duration::ZERO };
            let deck = self.deck.as_ref();
            current.shown(deck.map_or(current.entry, |deck| current.position(frame(deck), deck.spec.sample_rate)))
        };
        let advancing = self.sounding
            && self
                .deck
                .as_ref()
                .zip(current)
                .is_some_and(|(deck, current)| current.from.is_some_and(|from| deck.head.is_advancing_from(from)));
        let position = at(|deck| deck.head.heard());
        // An estimate can be past the end that the media states. Then it is shown to be there, and stays until it is put right.
        let is_held = current.zip(self.deck.as_ref()).is_some_and(|(current, deck)| {
            current.is_estimated
                && current.counted.is_none()
                && current.position(deck.head.heard(), deck.spec.sample_rate) > position
        });
        Snapshot {
            taken_at: now,
            playing: current.map(|current| current.id),
            phase: self.phase,
            play_requested: self.play_requested,
            position,
            is_estimated: current.is_some_and(|current| current.is_estimated && current.counted.is_none()),
            advancing: advancing && !is_held,
            buffered: at(|deck| deck.tape.written()),
            // An estimate that has been overtaken is at least this much.
            duration: current.and_then(|current| current.length).map(|length| length.max(position)),
            info: current.and_then(|current| current.info.clone()),
        }
    }

    // What the other threads report.

    /// `open` came to an end.
    pub fn opened(&mut self, open: &Open, outcome: Result<Voice, MediaError>, now: Instant) {
        self.tick(now);
        let id = open.id;
        let is_current = self.current.as_ref().is_some_and(|current| current.id == id);
        let track = if is_current { &mut self.current } else { &mut self.next };
        // The playing alone does not tell: it may have failed meanwhile, and be tried again.
        let is_awaited = |track: &&mut Track| matches!(track.stage, Stage::Opening) && track.cancel.is(&open.cancel);
        let Some(track) = track.as_mut().filter(is_awaited) else {
            // Nobody is waiting for it any more.
            self.retire(outcome);
            return;
        };
        match outcome {
            Ok(mut voice) => {
                let info = Arc::new(voice.info().clone());
                track.length = info.length.frames().map(|frames| frames_to_duration(frames, info.sample_rate));
                track.length_is_exact = matches!(info.length, Length::Exact(_));
                track.info = Some(info.clone());
                track.is_estimated = voice.is_estimated();
                if track.sought {
                    voice.start_at(track.within(track.entry), track.way);
                    track.is_estimated = track.may_be_estimated();
                }
                track.entry = voice.start();
                // The current one is heard up to there. What is to come next does not come, and there may be time for
                // something else.
                let failure = if is_current { None } else { voice.take_failure() };
                track.stage = Stage::Open(voice);
                self.events.push(Event::Opened { playing: id, info });
                match failure {
                    Some(error) => self.fail_next(PlaybackError::Media(Arc::new(error))),
                    None if is_current => self.record_current(),
                    None => self.join_next(),
                }
            }
            Err(error) => {
                let error = PlaybackError::Media(Arc::new(error));
                if is_current { self.fail_current(error) } else { self.fail_next(error) }
            }
        }
        self.tick(now);
    }

    /// The recorder has found where a voice begins.
    pub fn landed(&mut self, landed: &Landed, now: Instant) {
        self.tick(now);
        let edition = self.deck.as_ref().map(|deck| deck.cut.edition);
        let mut tracks = [&mut self.current, &mut self.next].into_iter().flatten();
        let Some(track) = tracks.find(|track| track.id == landed.id) else { return };
        if edition == Some(landed.edition) {
            // From here on the reader counts, and that is how it finds any of it again.
            track.is_estimated = landed.is_estimated;
            track.way = Way::Resume;
        }
        // This is about the media, and holds even if the sound is wanted from somewhere else by now.
        if let Some(info) = track.info.as_mut().filter(|info| info.seeking != landed.seeking) {
            *info = Arc::new(MediaInfo { seeking: landed.seeking, ..(**info).clone() });
        }
    }

    /// The recorder has written a voice to its end, and asks what follows.
    pub fn written(&mut self, written: Written, now: Instant) -> Cue {
        self.tick(now);
        let Written { id, edition, seam, until, end, failure } = written;
        if self.deck.as_ref().is_none_or(|deck| deck.cut.edition != edition) {
            self.retire(failure);
            return Cue::WasCut;
        }
        let failure = failure.map(Arc::new);
        // What was to come next and breaks off already does not come, so that there is time for something else. Unless the
        // output has begun to take it: then it is heard as far as it goes.
        if let Some(error) = &failure
            && self.next.as_ref().is_some_and(|next| next.id == id)
            && self.revoke_next().is_ok()
        {
            self.events.push(Event::Failed { playing: id, error: PlaybackError::Media(error.clone()) });
            self.tick(now);
            return Cue::WasCut;
        }
        let failed = failure.is_some();
        let is_current = self.current.as_ref().is_some_and(|current| current.id == id);
        let track = if is_current { &mut self.current } else { &mut self.next };
        let Some(track) = track.as_mut().filter(|track| track.id == id) else {
            self.retire(failure);
            return Cue::WasCut;
        };
        match track.length.filter(|_| track.length_is_exact) {
            _ if failed => {}
            Some(_) if track.is_estimated => track.counted = Some(end),
            _ if track.is_estimated => {}
            _ => {
                track.length = Some(end);
                track.length_is_exact = true;
            }
        }
        track.end = Some(End { seam, until, failure });

        let mut cue = Cue::Silence;
        if let Some(next) = self.next.as_mut().filter(|_| is_current && !failed) {
            match mem::replace(&mut next.stage, Stage::Recording) {
                Stage::Open(voice) => {
                    next.from = Some(until);
                    cue = Cue::Next(voice);
                }
                not_open => next.stage = not_open,
            }
        }
        self.tick(now);
        cue
    }

    /// Whether there is something to play and no output to play it on.
    pub fn needs_output(&self) -> bool {
        self.deck.is_none() && self.phase == Phase::Buffering
    }

    /// An output has been opened, and takes its sound from this tape.
    pub fn attach(
        &mut self,
        spec: StreamSpec,
        writer: TapeWriter,
        editor: TapeEditor,
        clock: Arc<HeardClock>,
        now: Instant,
    ) {
        let cut = editor.cut_after(self.last_edition);
        self.orders.push(Order::Attach { tape: writer, spec });
        self.deck = Some(Deck { spec, tape: editor, open: false, clock, head: PlayHead::new(), cut });
        self.stale = false;
        if let Some(current) = &mut self.current {
            current.from = Some(cut.frame);
            if matches!(current.stage, Stage::Recording) {
                self.orders.push(Order::Seek { to: current.entry, way: current.way, cut });
            }
        }
        self.record_current();
        self.tick(now);
    }

    /// The output broke. What was heard last is where it goes on, on the next one.
    pub fn detach(&mut self, now: Instant) {
        self.tick(now);
        let Some(deck) = self.deck.take() else { return };
        self.last_edition = deck.cut.edition;
        if let Some(current) = &mut self.current {
            let position = current.position(deck.head.heard(), deck.spec.sample_rate);
            // With nothing heard yet, the item's own start still counts.
            current.sought |= position != current.entry;
            current.entry = position;
        }
        if matches!(self.phase, Phase::Buffering | Phase::Ready) {
            self.start_over();
        }
        self.tick(now);
    }

    /// No output can be opened, or the one that was opened does not work.
    pub fn output_failed(&mut self, error: OutputError, now: Instant) {
        self.detach(now);
        self.fail_current(PlaybackError::Output(Arc::new(error)));
        self.tick(now);
    }

    // What the control thread is to do.

    /// The next thing to do with the output's stream, if there is anything. `running` is what it does now.
    pub fn device_step(&mut self, running: bool, now: Instant) -> Option<DeviceStep> {
        let deck = self.deck.as_mut()?;
        if running && self.linger.is_some_and(|until| now < until) {
            if !self.sounding {
                return None;
            }
            // It has played everything and runs on silence, so that new sound can follow as it is.
            self.stale = false;
        }
        self.linger = self.linger.filter(|_| !self.sounding);
        if running && (self.stale || !self.sounding) {
            return Some(DeviceStep::Stop);
        }
        if mem::take(&mut self.stale) {
            return Some(DeviceStep::Flush);
        }
        if !self.sounding {
            return None;
        }
        // Not before the old sound is out of the output: what it took now would be thrown away with that.
        if !deck.open {
            deck.tape.open();
            deck.open = true;
        }
        (!running).then_some(DeviceStep::Start)
    }

    pub fn take_opens(&mut self) -> Vec<Open> {
        mem::take(&mut self.opens)
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        mem::take(&mut self.events)
    }

    /// What nobody needs any more, to be dropped once the session is not locked. Items, their bytes and the errors of both
    /// are the host's: letting go of them runs its code, which may be waiting for the session at that moment.
    pub fn take_retired(&mut self) -> Vec<Box<dyn Any + Send>> {
        mem::take(&mut self.retired)
    }

    /// How many frames of the tape the output has taken.
    #[cfg(test)]
    pub fn taken(&self) -> u64 {
        self.deck.as_ref().map_or(0, |deck| deck.tape.claimed())
    }

    /// The position of the current playing as its reader counts, whether that is from an estimate, and whether the reader has gone
    /// there.
    #[cfg(test)]
    pub fn counted_position(&self) -> Option<(Duration, bool, bool)> {
        let current = self.current.as_ref()?;
        Some((self.position(), current.is_estimated, current.way == Way::Resume))
    }

    /// How many frames of the tape have been heard, if the listener is in the current item.
    #[cfg(test)]
    pub fn heard(&self) -> Option<u64> {
        let (deck, from) = self.deck.as_ref().zip(self.current.as_ref()?.from)?;
        Some(deck.head.heard()).filter(|heard| *heard > from)
    }

    /// Whether the recorder is to say so whenever it has written something.
    pub fn is_waiting_for_sound(&self) -> bool {
        self.phase == Phase::Buffering
    }

    /// When something will happen by time alone.
    pub fn next_change(&self, now: Instant) -> Option<Instant> {
        if !self.sounding {
            return self.linger.filter(|until| *until > now);
        }
        let (deck, current) = self.deck.as_ref().zip(self.current.as_ref())?;
        let started = current.from.filter(|_| !current.started).map(|from| from + 1);
        // Before the end the tape may run dry, unless more is written until then.
        let over = current.end.as_ref().map_or(u64::MAX, |end| end.until).min(deck.tape.written());
        let due = self.preparation_time().map(|position| {
            current.from.unwrap_or(0)
                + duration_to_frames(position.saturating_sub(current.entry), deck.spec.sample_rate)
        });
        let frame = [started, Some(over), due].into_iter().flatten().min()?;
        let at = deck.clock.time_of(frame).unwrap_or(now);
        Some(at.max(now + SHORTEST_WAIT))
    }

    // Inside.

    fn retire(&mut self, gone: impl Any + Send) {
        self.retired.push(Box::new(gone));
    }

    /// The current track, if it is `playing`.
    fn current(&mut self, playing: PlayingId) -> Result<&mut Track, NotCurrent> {
        self.current.as_mut().filter(|current| current.id == playing).ok_or(NotCurrent)
    }

    /// Brings everything up to date with what has been heard by `now`.
    pub fn tick(&mut self, now: Instant) {
        while self.advance(now) {}
        if self.preparation_time().is_some_and(|due| self.position() >= due)
            && let Some(next) = &mut self.next
        {
            self.opens.push(next.open());
        }
        let sounding = self.play_requested && self.phase == Phase::Ready;
        if sounding != self.sounding {
            self.sounding = sounding;
            self.orders.set_draining(sounding);
            if let Some(deck) = &mut self.deck {
                deck.head.set_moving(sounding);
            }
        }
        let state = (self.phase, self.play_requested);
        if state != self.told {
            self.told = state;
            self.events.push(Event::StateChanged { phase: self.phase, play_requested: self.play_requested });
        }
    }

    /// Moves on by one change of phase or playing, if what has been written and heard by `now` makes for one.
    fn advance(&mut self, now: Instant) -> bool {
        let (Some(deck), Some(current)) = (&mut self.deck, &mut self.current) else { return false };
        let heard = deck.head.advance(&deck.clock, deck.tape.claimed(), now);
        let Some(from) = current.from else { return false };
        match self.phase {
            Phase::Buffering => {
                let written = deck.tape.written();
                let ready = written.saturating_sub(deck.tape.claimed().max(from));
                // What the output takes as it starts is gone at once, and the rest has to last until more is written. At least
                // there has to be something, and there cannot be more than the tape holds.
                let enough = duration_to_frames(deck.spec.latency + self.enough, deck.spec.sample_rate);
                let enough = enough.clamp(1, deck.tape.capacity() as u64);
                if ready >= enough || current.end.as_ref().is_some_and(|end| written >= end.until) {
                    self.phase = Phase::Ready;
                    return true;
                }
            }
            Phase::Ready if self.play_requested => {
                if !current.started && heard > from {
                    current.started = true;
                    self.events.push(Event::Started { playing: current.id });
                }
                match &current.end {
                    Some(end) if heard >= end.until => {
                        self.end_current();
                        if self.phase != Phase::Ready {
                            self.linger = Some(now + LINGER);
                        }
                        return true;
                    }
                    _ if heard >= deck.tape.written() => {
                        // It ran dry. To go on with every bit that arrives would make it stutter.
                        deck.tape.close();
                        deck.open = false;
                        self.enough = self.config.resume_buffer;
                        self.phase = Phase::Buffering;
                        return true;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        false
    }

    /// Everything of the current playing has been heard.
    fn end_current(&mut self) {
        let Some(current) = &mut self.current else { return };
        if let Some(failure) = current.end.as_ref().and_then(|end| end.failure.clone()) {
            self.fail_current(PlaybackError::Media(failure));
            return;
        }
        self.events.push(Event::Ended { playing: current.id });
        match self.next.take() {
            None => self.phase = Phase::Ended,
            // Its sound is on the tape already, and being heard.
            Some(next) if matches!(next.stage, Stage::Recording) => {
                self.orders.push(Order::Advance { to: next.id });
                let gone = self.current.replace(next);
                self.retire(gone);
            }
            Some(next) => self.replace_current(next),
        }
    }

    /// Plays `track` instead of everything there is.
    fn replace_current(&mut self, mut track: Track) {
        if matches!(track.stage, Stage::Closed) {
            self.opens.push(track.open());
        }
        let gone = (self.current.replace(track), self.next.take());
        self.retire(gone);
        self.orders.push(Order::Clear);
        self.start_over();
        self.record_current();
    }

    /// Nothing that is on the tape is to be heard any more. The sound of the current track begins anew.
    ///
    /// The recorder may be waiting for the bytes of what follows at this moment, and the current track must not have to wait
    /// with it. So if that is with the recorder it is let go of, which ends the waiting, and opened again when it is needed.
    fn start_over(&mut self) {
        self.cut_everything();
        self.phase = Phase::Buffering;
        self.enough = self.config.start_buffer;
        if let Some(current) = &mut self.current {
            current.from = self.deck.as_ref().map(|deck| deck.cut.frame);
            let end = current.end.take();
            self.retire(end.and_then(|end| end.failure));
        }
        if let Some(next) = self.next.take_if(|next| matches!(next.stage, Stage::Recording)) {
            // What it began at may have been an estimate, which would lead somewhere else from there.
            self.next = Some(next.closed());
            self.retire(next);
        }
    }

    fn cut_everything(&mut self) {
        if let Some(deck) = &mut self.deck {
            deck.cut = deck.tape.cut_unread();
            deck.open = false;
            self.stale = true;
        }
    }

    /// Has the current track written, if it is open and there is a tape.
    fn record_current(&mut self) {
        if let (Some(deck), Some(current)) = (&self.deck, &mut self.current)
            && matches!(current.stage, Stage::Open(_))
            && let Stage::Open(voice) = mem::replace(&mut current.stage, Stage::Recording)
        {
            self.orders.push(Order::Load { voice, cut: deck.cut });
        }
    }

    /// Has the next track written after the current one, if it is open and the current one has come to its end already.
    /// Otherwise the recorder asks for it when it gets there.
    fn join_next(&mut self) {
        if let (Some(deck), Some(current), Some(next)) = (&mut self.deck, &self.current, &mut self.next)
            && let Some(end) = current.end.as_ref().filter(|end| end.failure.is_none())
            && matches!(next.stage, Stage::Open(_))
            // The tape ends with the current track, so the output cannot be past that.
            && let Some(cut) = deck.tape.cut_between(end.seam, end.until)
            && let Stage::Open(voice) = mem::replace(&mut next.stage, Stage::Recording)
        {
            deck.cut = cut;
            next.from = Some(end.until);
            self.orders.push(Order::Join { voice, cut });
        }
    }

    /// Takes back what was to come next, unless it has begun.
    fn revoke_next(&mut self) -> Result<(), NotCurrent> {
        let (Some(current), Some(next)) = (&self.current, &self.next) else { return Ok(()) };
        if let (Stage::Recording, Some(deck), Some(end)) = (&next.stage, &mut self.deck, &current.end) {
            deck.cut = deck.tape.cut_between(end.seam, end.until).ok_or(NotCurrent)?;
            self.orders.push(Order::Unjoin { id: next.id, cut: deck.cut });
        }
        let gone = self.next.take();
        self.retire(gone);
        Ok(())
    }

    /// What was to come next does not come.
    fn fail_next(&mut self, error: PlaybackError) {
        let Some(next) = self.next.take() else {
            self.retire(error);
            return;
        };
        self.events.push(Event::Failed { playing: next.id, error });
        self.retire(next);
    }

    fn fail_current(&mut self, error: PlaybackError) {
        let position = self.position();
        // Its bytes are of no more use. Another try opens them anew.
        let Some(again) = self.current.as_ref().map(|current| current.closed_at(position)) else {
            self.retire(error);
            return;
        };
        let playing = again.id;
        let gone = self.current.replace(again);
        self.retire(gone);
        self.phase = Phase::Failed;
        self.events.push(Event::Failed { playing, error });
    }

    /// The position in the current media that has been heard.
    fn position(&self) -> Duration {
        match (&self.current, &self.deck) {
            (Some(current), Some(deck)) => current.position(deck.head.heard(), deck.spec.sample_rate),
            (Some(current), None) => current.entry,
            (None, _) => Duration::ZERO,
        }
    }

    /// The position of the current playing from which on the next one is to be open. Nothing is opened earlier, since an
    /// open connection that nobody reads from may not last.
    fn preparation_time(&self) -> Option<Duration> {
        let current = self.current.as_ref()?;
        self.next.as_ref().filter(|next| matches!(next.stage, Stage::Closed))?;
        match &current.end {
            Some(end) => end.failure.is_none().then_some(Duration::ZERO),
            None if self.phase == Phase::Ready => Some(current.length?.saturating_sub(self.config.prepare_ahead)),
            None => None,
        }
    }
}

//! The engine as the host sees it, and the threads behind it.
//!
//! | thread | what it does | what it may wait for |
//! |---|---|---|
//! | the host's | calls [`Engine`] | nothing: a call changes the [`Session`] and returns |
//! | control | runs the output's stream | the output |
//! | events | tells the host what happened | the host's observer |
//! | recorder | decodes and converts | the bytes of the items being written |
//! | one per opening | opens an item | its bytes |
//! | the output's | takes sound from the tape | nothing |
//!
//! While nothing changes they all sleep. The recorder wakes up every few seconds to fill the tape, and control when
//! something is due; during a pause neither does.

use std::{
    fmt,
    num::NonZeroU64,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    clock::HeardClock,
    media::{Aim, Item, MediaError, MediaOpener},
    output::{AudioOutput, AudioStream, OutputAlarm, OutputError, SoundSource, Volume},
    recorder::{Cue, Director, Landed, Order, Orders, Recorder, Step, Voice, Written},
    session::{DeviceStep, Event, NotCurrent, Open, PlayingId, Session, Snapshot},
    tape::tape,
    time::duration_to_frames,
};

/// How much is prepared in advance, and when.
///
/// The defaults are for music from anywhere. More in advance means fewer wake-ups and more memory: a second of stereo
/// sound at 48 kHz takes 384 kB.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// How much finished sound is kept at least, besides what the output takes at once. It is refilled when half of it is
    /// used up, in one go: in between no decoder runs, and the processor can sleep. Together they are at most 8 388 608
    /// frames, which is less than three minutes at 48 kHz and eleven seconds at 768 kHz.
    pub buffer: Duration,
    /// How much of it has to be there for a playing to begin.
    pub start_buffer: Duration,
    /// How much of it has to be there to go on after the bytes did not keep up.
    pub resume_buffer: Duration,
    /// How long before the end of an item the next one is opened.
    pub prepare_ahead: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            buffer: Duration::from_secs(5),
            start_buffer: Duration::from_millis(200),
            resume_buffer: Duration::from_secs(1),
            prepare_ahead: Duration::from_secs(20),
        }
    }
}

impl Config {
    /// The same with every value where it can work: a buffer that is never full enough to begin would never begin.
    fn sanitized(self) -> Self {
        let buffer = self.buffer.clamp(Duration::from_millis(100), Duration::from_secs(40));
        Self {
            buffer,
            start_buffer: self.start_buffer.min(buffer / 2),
            resume_buffer: self.resume_buffer.min(buffer / 2),
            ..self
        }
    }
}

/// **Plays one item after the other, without a gap between them.**
///
/// There is a *current* playing, and there can be a *next* one: [`load`](Self::load) makes an item the current one, and
/// [`set_next`](Self::set_next) says what follows it. When the current one has been heard to its end, the next one is
/// already being heard, and is the current one from then on; the host is told ([`Event::Started`]) and says what comes
/// next again. Lists, their order, shuffling and repeating are all the host's: whatever it plays is a chain of answers
/// to "what follows this one?".
///
/// # What a call promises
///
/// Every call takes effect before it returns. A [`snapshot`](Self::snapshot) right after a [`seek`](Self::seek) is at
/// the target, and a [`set_next`](Self::set_next) that returned `Ok` decides what is heard. No call waits for bytes, for
/// a decoder or for the output, and any of them may come from any thread, also from within the observer.
pub struct Engine {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Engine {
    /// An engine that opens media with `media`, plays on `output`, and tells `observer` what happens.
    ///
    /// The observer is called on a thread of the engine's, one event at a time and in their order. The output is not
    /// opened before there is something to play.
    pub fn new(
        config: Config,
        media: impl MediaOpener + 'static,
        output: impl AudioOutput + 'static,
        observer: impl FnMut(Event) + Send + 'static,
    ) -> Self {
        let config = config.sanitized();
        let orders = Arc::new(Orders::default());
        let shared = Arc::new(Shared {
            session: Mutex::new(Session::new(config, orders.clone())),
            changed: Condvar::new(),
            orders,
            waiting_for_sound: AtomicBool::new(false),
            lost_stream: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            volume: Arc::new(Volume::new(1.0)),
            last_playing: AtomicU64::new(0),
        });
        let (controlling, recording, telling) = (shared.clone(), shared.clone(), shared.clone());
        let (events, told) = mpsc::channel();
        let control = move || {
            let control = Control {
                shared: controlling,
                media: Arc::new(media),
                output: Box::new(output),
                events,
                buffer: config.buffer,
                stream: None,
                streams: 0,
            };
            control.run();
        };
        let threads = vec![
            spawn("engine-control", control),
            spawn("engine-record", move || record(&recording)),
            spawn("engine-events", move || tell(&telling, told, observer)),
        ];
        Self { shared, threads }
    }

    /// Makes `item` the current one, in place of everything there was, and says which playing that is. With `play` it is
    /// heard as soon as it can be; without, it gets ready and waits.
    pub fn load(&self, item: Item, play: bool) -> PlayingId {
        let id = self.shared.new_playing();
        self.shared.with_session(|session, now| session.load(id, item, play, now));
        id
    }

    /// Says what follows the playing `after`, which has to be the current one, and which playing that will be.
    ///
    /// It replaces what was said before. That is possible until the very end of `after`, even though the sound of what
    /// was to follow has long been prepared; once that is being played, this is refused, and the host will find that
    /// `after` is over. After a playing that has [ended](crate::Phase::Ended) the item follows at once.
    pub fn set_next(&self, after: PlayingId, item: Item) -> Result<PlayingId, NotCurrent> {
        let id = self.shared.new_playing();
        self.shared.with_session(|session, now| session.set_next(after, id, item, now))?;
        Ok(id)
    }

    /// Lets nothing follow the playing `after`, under the conditions of [`set_next`](Self::set_next).
    pub fn clear_next(&self, after: PlayingId) -> Result<(), NotCurrent> {
        self.shared.with_session(|session, now| session.clear_next(after, now))
    }

    /// Plays whatever is current, as soon as it can be heard.
    pub fn play(&self) {
        self.shared.with_session(Session::play);
    }

    /// Keeps whatever is current from being heard. What comes next waits, too.
    pub fn pause(&self) {
        self.shared.with_session(Session::pause);
    }

    /// Goes on with the playing `playing`, which has to be the current one, from `position`, or from its end if that is
    /// past it. A playing that failed is tried again from there.
    ///
    /// That is exact in all media that are made as usual. In exceptional ones it can be off without anyone knowing, as only reading
    /// everything up to there would tell ([`AudioReader::seek`](crate::AudioReader::seek)).
    pub fn seek(&self, playing: PlayingId, position: Duration) -> Result<(), NotCurrent> {
        self.shared.with_session(|session, now| session.seek(playing, position, Aim::Exact, now))
    }

    /// As [`seek`](Self::seek), but need only lead to about `position` if the exact place could only be found by reading everything
    /// before it. How far off it can be, and whether there are such places at all, the media [tells](crate::Seeking).
    ///
    /// [`Snapshot::is_estimated`] says whether the position is only about right now. It is until something exact is sought, or
    /// the end comes in sight and shows how far off it was.
    pub fn seek_near(&self, playing: PlayingId, position: Duration) -> Result<(), NotCurrent> {
        self.shared.with_session(|session, now| session.seek(playing, position, Aim::Near, now))
    }

    /// Lets go of everything there is to play.
    pub fn stop(&self) {
        self.shared.with_session(Session::stop);
    }

    /// Plays at `volume`: 1 is the sound as it is, 0 is silence. Applies to everything until it is set again.
    pub fn set_volume(&self, volume: f32) {
        self.shared.volume.set(if volume.is_finite() { volume.max(0.0) } else { 1.0 });
    }

    /// Where playback is now.
    pub fn snapshot(&self) -> Snapshot {
        self.shared.with_session(Session::snapshot)
    }
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Engine").field(&self.snapshot()).finish()
    }
}

/// Ends playback and waits for the engine's threads, unless it is one of them that lets go of the engine.
impl Drop for Engine {
    fn drop(&mut self) {
        // This cancels whatever the bytes are doing, which is all that could keep the recorder.
        self.stop();
        self.shared.closing.store(true, Ordering::Release);
        self.shared.orders.push(Order::Quit);
        drop(self.shared.lock());
        self.shared.changed.notify_all();
        for thread in self.threads.drain(..) {
            if thread.thread().id() != thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

/// What the threads share.
struct Shared {
    session: Mutex<Session>,
    /// The control thread sleeps on this. Raised whenever the session may have changed.
    changed: Condvar,
    orders: Arc<Orders>,
    /// Whether the session has to know of every bit of sound that is written. It does for a moment, until there is
    /// enough to begin; asking the session itself each time would be a lock per decoded block.
    waiting_for_sound: AtomicBool,
    /// The number of the newest stream that broke ([`Control::streams`]).
    lost_stream: AtomicU64,
    closing: AtomicBool,
    volume: Arc<Volume>,
    last_playing: AtomicU64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Calls `change` with the session and the time, and has the control thread see to what follows from it.
    fn with_session<T>(&self, change: impl FnOnce(&mut Session, Instant) -> T) -> T {
        let (result, retired) = {
            let mut session = self.lock();
            let result = change(&mut session, Instant::now());
            self.note_waiting(&session);
            (result, session.take_retired())
        };
        self.changed.notify_all();
        drop(retired);
        result
    }

    fn note_waiting(&self, session: &Session) {
        self.waiting_for_sound.store(session.is_waiting_for_sound(), Ordering::Relaxed);
    }

    fn new_playing(&self) -> PlayingId {
        let id = self.last_playing.fetch_add(1, Ordering::Relaxed) + 1;
        PlayingId::new(NonZeroU64::new(id).expect("nobody lives to see 2^64 playings"))
    }
}

impl Director for Shared {
    fn landed(&self, landed: Landed) {
        self.with_session(|session, now| session.landed(&landed, now));
    }

    fn written(&self, written: Written) -> Cue {
        self.with_session(|session, now| session.written(written, now))
    }
}

fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    thread::Builder::new().name(name.to_owned()).spawn(run).expect("the system can start a thread")
}

/// The recorder's thread.
fn record(shared: &Shared) {
    let mut recorder = Recorder::default();
    loop {
        while let Some(order) = shared.orders.take() {
            if matches!(order, Order::Quit) {
                return;
            }
            recorder.obey(order);
        }
        let step = recorder.step(shared);
        if shared.waiting_for_sound.load(Ordering::Relaxed) {
            shared.with_session(Session::tick);
        }
        match step {
            Step::Worked => {}
            Step::Full(drained_in) => shared.orders.wait(Some(drained_in)),
            Step::Idle => shared.orders.wait(None),
        }
    }
}

/// The thread that tells the host what happened. However long the host takes over it, the output is seen to.
fn tell(shared: &Shared, events: mpsc::Receiver<Event>, mut observer: impl FnMut(Event)) {
    for event in events {
        if shared.closing.load(Ordering::Acquire) {
            return;
        }
        observer(event);
    }
}

/// Opens an item for a playing, on a thread of its own.
fn open(media: &dyn MediaOpener, open: &Open) -> Result<Voice, MediaError> {
    let bytes = open.item.origin.source();
    if !open.cancel.watch(&bytes) {
        return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
    }
    let size = bytes.open()?;
    Voice::new(open.id, media.open(bytes, size)?, open.item.start, open.item.aim)
}

/// An open stream of the output.
struct Running {
    stream: Box<dyn AudioStream>,
    clock: Arc<HeardClock>,
    number: u64,
    running: bool,
    /// Whether it ever ran.
    proven: bool,
}

/// The control thread.
struct Control {
    shared: Arc<Shared>,
    media: Arc<dyn MediaOpener>,
    output: Box<dyn AudioOutput>,
    events: mpsc::Sender<Event>,
    buffer: Duration,
    stream: Option<Running>,
    /// How many streams have been opened so far.
    streams: u64,
}

impl Control {
    fn run(mut self) {
        loop {
            let shared = self.shared.clone();
            let mut session = shared.lock();
            if shared.closing.load(Ordering::Acquire) {
                return;
            }
            let now = Instant::now();
            session.tick(now);
            shared.note_waiting(&session);
            let lost =
                self.stream.as_ref().is_some_and(|stream| stream.number == shared.lost_stream.load(Ordering::Acquire));
            let running = self.stream.as_ref().is_some_and(|stream| stream.running);
            let step = session.device_step(running, now).filter(|_| !lost);
            let (opens, events, needs_output) = (session.take_opens(), session.take_events(), session.needs_output());
            let retired = session.take_retired();

            if opens.is_empty() && events.is_empty() && !needs_output && !lost && step.is_none() && retired.is_empty() {
                let wait = session.next_change(now).map(|at| at.saturating_duration_since(now));
                match wait {
                    Some(wait) => drop(shared.changed.wait_timeout(session, wait)),
                    None => drop(shared.changed.wait(session)),
                }
                continue;
            }

            drop(session);
            drop(retired);
            for request in opens {
                self.open_item(request);
            }
            if lost {
                self.lose_stream();
            } else if needs_output {
                self.open_output();
            } else if let Some(step) = step {
                self.operate(step);
            }
            for event in events {
                // Nobody is left to be told only when the engine is being closed.
                let _ = self.events.send(event);
            }
        }
    }

    fn open_item(&self, request: Open) {
        let (shared, media) = (self.shared.clone(), self.media.clone());
        spawn("engine-open", move || {
            let outcome = open(&*media, &request);
            shared.with_session(|session, now| session.opened(&request, outcome, now));
        });
    }

    fn open_output(&mut self) {
        if let Err(error) = self.try_open_output() {
            self.shared.with_session(|session, now| session.output_failed(error, now));
        }
    }

    fn try_open_output(&mut self) -> Result<(), OutputError> {
        // The old stream first: some devices have only one.
        self.stream = None;
        let spec = self.output.spec()?;
        if spec.sample_rate == 0 || spec.channels == 0 {
            return Err(OutputError::new("it takes no sound"));
        }
        self.streams += 1;
        let number = self.streams;
        let clock = Arc::new(HeardClock::new(spec.sample_rate));
        let frames = duration_to_frames(self.buffer + spec.latency, spec.sample_rate) as usize;
        let (writer, reader, editor) = tape(usize::from(spec.channels), frames);
        let shared = Arc::downgrade(&self.shared);
        let alarm = OutputAlarm::new(move || {
            if let Some(shared) = shared.upgrade() {
                // An older stream may say so as late as this, and is not to hide that the newer one did.
                shared.lost_stream.fetch_max(number, Ordering::AcqRel);
                drop(shared.lock());
                shared.changed.notify_all();
            }
        });
        let source = SoundSource::new(spec, reader, clock.clone(), self.shared.volume.clone(), alarm);
        let stream = self.output.open(source)?;
        self.stream = Some(Running { stream, clock: clock.clone(), number, running: false, proven: false });
        self.shared.with_session(|session, now| session.attach(spec, writer, editor, clock, now));
        Ok(())
    }

    /// The stream does not work any more. The session will ask for another one if it still needs it.
    fn lose_stream(&mut self) {
        self.stream = None;
        self.shared.with_session(Session::detach);
    }

    fn operate(&mut self, step: DeviceStep) {
        let Some(running) = &mut self.stream else { return };
        let outcome = match step {
            DeviceStep::Start => running.stream.start(),
            DeviceStep::Stop => running.stream.stop(),
            DeviceStep::Flush => running.stream.flush(),
        };
        match (outcome, step) {
            (Ok(()), DeviceStep::Start) => {
                running.running = true;
                running.proven = true;
            }
            (Ok(()), DeviceStep::Stop) => {
                running.running = false;
                // No sound is taken any more, so this cannot overtake a new record.
                running.clock.forget();
            }
            (Ok(()), DeviceStep::Flush) => {}
            // A stream that worked before may have lost its device, and another one may work.
            (Err(_), _) if running.proven => self.lose_stream(),
            (Err(error), _) => {
                self.stream = None;
                self.shared.with_session(|session, now| session.output_failed(error, now));
            }
        }
    }
}

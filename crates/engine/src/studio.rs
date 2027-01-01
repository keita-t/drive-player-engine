//! **The engine without its threads**, for tests: time is a number that the test moves on, and everything that the
//! threads would do is done in one fixed order in between.
//!
//! What a listener would hear is recorded frame by frame, and each frame says which media it is from and which of its
//! frames it is. So a test states what is heard, and not what the engine did for it.

mod behaviour;
mod chaos;

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    fmt, io,
    num::NonZeroU64,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{
    clock::HeardClock,
    engine::Config,
    media::{AudioReader, ByteOrigin, ByteSource, Item, Length, MediaError, MediaInfo, PcmBlock, Speaker},
    output::{OutputAlarm, OutputError, SoundSource, StreamSpec, Volume},
    recorder::{Cue, Director, Orders, Recorder, Step, Voice, Written},
    session::{DeviceStep, Event, NotCurrent, Open, Phase, PlayingId, Session, Snapshot},
    tape::tape,
    time::duration_to_frames,
};

/// Low, since every frame is looked at.
pub(crate) const RATE: u32 = 8_000;

/// How often the output asks for sound, and time moves on.
pub(crate) const PERIOD: Duration = Duration::from_millis(10);
pub(crate) const PERIOD_FRAMES: usize = 80;

/// How many frames a media gives at a time: an uneven number, so that no end of a block falls on a period of the output.
const BLOCK: u64 = 1_009;

/// Sample values are whole multiples of this, which an `f32` holds exactly.
const UNIT: f32 = 1.0 / 16_777_216.0;

/// What tells media apart in the samples: frame `n` of media `m` has the value `m * 500_000 + n` units.
const PER_MEDIA: u64 = 500_000;

/// The highest number a media can have.
pub(crate) const MEDIA_NUMBERS: u64 = 32;

/// A media made of its own frame numbers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TestMedia {
    /// From 1 to [`MEDIA_NUMBERS`].
    pub number: u64,
    pub frames: u64,
    pub rate: u32,
    /// The frame its bytes cannot be read from on.
    pub broken_at: Option<u64>,
    /// The bytes cannot even be opened.
    pub unopenable: bool,
    /// The length it says it has, if that is not the one it has.
    pub stated: Option<Length>,
    /// A run of frames that is missing in the middle.
    pub hole: Option<(u64, u64)>,
    /// Whoever reads on from this frame waits until the bytes are cancelled.
    pub stuck_at: Option<u64>,
}

impl TestMedia {
    pub fn new(number: u64, frames: u64) -> Self {
        Self {
            number,
            frames,
            rate: RATE,
            broken_at: None,
            unopenable: false,
            stated: None,
            hole: None,
            stuck_at: None,
        }
    }

    pub fn item(self) -> Item {
        let media = MEDIA.with_borrow_mut(|media| {
            media.push(self);
            media.len() as u64 - 1
        });
        Item::new(TestOrigin { media, _own: HostsOwn })
    }
}

thread_local! {
    /// The media of the test that runs on this thread.
    static MEDIA: RefCell<Vec<TestMedia>> = const { RefCell::new(Vec::new()) };
}

thread_local! {
    /// Whether the session is being used on this thread. With threads it would be locked.
    static IN_SESSION: Cell<bool> = const { Cell::new(false) };
}

/// Part of everything that is the host's. The engine must not let go of that while it holds the session: what the host does
/// then may need the session, too.
#[derive(Debug)]
struct HostsOwn;

impl Drop for HostsOwn {
    fn drop(&mut self) {
        assert!(
            std::thread::panicking() || !IN_SESSION.get(),
            "something of the host's is let go of within the session"
        );
    }
}

/// Why the bytes of a [`TestMedia`] break off.
#[derive(Debug)]
struct TestError(#[allow(dead_code, reason = "it is there to be dropped")] HostsOwn);

impl fmt::Display for TestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("as asked for")
    }
}

impl std::error::Error for TestError {}

/// Where the bytes of a [`TestMedia`] come from: its place among the test's media.
struct TestOrigin {
    media: u64,
    _own: HostsOwn,
}

impl ByteOrigin for TestOrigin {
    fn source(&self) -> Arc<dyn ByteSource> {
        Arc::new(TestBytes { media: self.media, cancelled: AtomicBool::new(false), _own: HostsOwn })
    }
}

/// Stands for the bytes of a [`TestMedia`]. Nobody reads them: their size says which one it is.
struct TestBytes {
    media: u64,
    cancelled: AtomicBool,
    _own: HostsOwn,
}

impl ByteSource for TestBytes {
    fn open(&self) -> io::Result<u64> {
        Ok(self.media)
    }

    fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Relaxed) { Err(io::ErrorKind::Interrupted.into()) } else { Ok(0) }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

pub(crate) struct TestReader {
    media: TestMedia,
    bytes: Arc<dyn ByteSource>,
    /// The bytes the recorder waits for.
    awaited: Awaited,
    info: MediaInfo,
    at: u64,
}

/// Bytes that somebody waits for in vain, until they are cancelled.
type Awaited = Arc<Mutex<Option<Arc<dyn ByteSource>>>>;

impl TestReader {
    fn new(media: TestMedia, bytes: Arc<dyn ByteSource>, awaited: Awaited) -> Self {
        let info = MediaInfo {
            container: "test".into(),
            codec: "count".into(),
            sample_rate: media.rate,
            speakers: vec![Speaker::FrontCenter],
            bits_per_sample: None,
            bit_rate: None,
            length: media.stated.unwrap_or(Length::Exact(media.frames)),
        };
        Self { media, bytes, awaited, info, at: 0 }
    }
}

impl AudioReader for TestReader {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn seek(&mut self, frame: u64) -> Result<u64, MediaError> {
        self.at = frame.min(self.media.frames);
        Ok(self.at)
    }

    fn read(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError> {
        if let Some((from, count)) = self.media.hole
            && (from..from + count).contains(&self.at)
        {
            self.at = from + count;
        }
        self.bytes.read_at(0, &mut [])?;
        if self.media.broken_at.is_some_and(|broken| self.at >= broken) {
            return Err(io::Error::other(TestError(HostsOwn)).into());
        }
        let hole = self.media.hole.map(|(from, _)| from).filter(|from| *from > self.at).unwrap_or(u64::MAX);
        let broken = self.media.broken_at.unwrap_or(u64::MAX);
        let stuck = self.media.stuck_at.filter(|stuck| *stuck > self.at).unwrap_or(u64::MAX);
        let end = (self.at + BLOCK).min(self.media.frames).min(broken).min(stuck).min(hole);
        if self.at >= end {
            return Ok(false);
        }
        if end == stuck {
            // These are the last frames there are, and the recorder is going to ask for more.
            *self.awaited.lock().unwrap() = Some(self.bytes.clone());
        }
        block.start = self.at;
        block.samples.clear();
        block.samples.extend((self.at..end).map(|frame| (self.media.number * PER_MEDIA + frame) as f32 * UNIT));
        self.at = end;
        Ok(true)
    }
}

/// What a listener hears in one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    Silence,
    /// This frame of this media.
    Frame(u64, u64),
}

impl Heard {
    fn from_sample(sample: f32) -> Self {
        match (sample / UNIT) as u64 {
            0 => Self::Silence,
            value => Self::Frame(value / PER_MEDIA, value % PER_MEDIA),
        }
    }
}

/// The session, where the recorder can ask it.
struct Desk {
    session: RefCell<Session>,
    now: Instant,
}

impl Desk {
    /// As the engine does it with its lock: what the session has no more use for is let go of afterwards.
    fn session<T>(&self, change: impl FnOnce(&mut Session, Instant) -> T) -> T {
        let (result, retired) = {
            let mut session = self.session.borrow_mut();
            IN_SESSION.set(true);
            let result = change(&mut session, self.now);
            IN_SESSION.set(false);
            (result, session.take_retired())
        };
        drop(retired);
        result
    }
}

impl Director for Desk {
    fn written(&self, written: Written) -> Cue {
        self.session(|session, now| session.written(written, now))
    }
}

pub(crate) struct Studio {
    desk: Desk,
    orders: Arc<Orders>,
    recorder: Recorder,
    config: Config,
    begun: Instant,
    playings: u64,
    /// The output: how much it holds, what it holds, and whether it runs.
    latency_frames: usize,
    sound: Option<(SoundSource, Arc<HeardClock>)>,
    device: VecDeque<f32>,
    pub running: bool,
    /// How much earlier than it is heard the output says that sound will be heard.
    pub early: Duration,
    /// The output cannot be opened.
    pub no_output: bool,
    /// The recorder gets nothing done, as when it waits for bytes.
    pub stalled: bool,
    /// How many frames, about, the recorder gets done in a period, if not all that it wants.
    pub recorder_pace: Option<u64>,
    /// Openings wait until this is unset.
    pub opening_stalled: bool,
    opening: Vec<Open>,
    awaited: Awaited,
    /// Bytes that do not come have come after all.
    pub unstuck: bool,
    pub heard: Vec<Heard>,
    pub events: Vec<Event>,
    /// How often the recorder had something to do.
    pub recorder_steps: usize,
}

impl Studio {
    pub fn new() -> Self {
        Self::with_latency(Duration::from_millis(40))
    }

    pub fn with_latency(latency: Duration) -> Self {
        let config = Config::default();
        let orders = Arc::new(Orders::default());
        let now = Instant::now();
        Self {
            desk: Desk { session: RefCell::new(Session::new(config, orders.clone())), now },
            orders,
            recorder: Recorder::default(),
            config,
            begun: now,
            playings: 0,
            latency_frames: (latency.as_millis() as usize) * RATE as usize / 1_000,
            sound: None,
            device: VecDeque::new(),
            running: false,
            early: Duration::ZERO,
            no_output: false,
            stalled: false,
            recorder_pace: None,
            opening_stalled: false,
            opening: Vec::new(),
            awaited: Awaited::default(),
            unstuck: false,
            heard: Vec::new(),
            events: Vec::new(),
            recorder_steps: 0,
        }
    }

    fn session<T>(&mut self, change: impl FnOnce(&mut Session, Instant) -> T) -> T {
        self.desk.session(change)
    }

    fn new_playing(&mut self) -> PlayingId {
        self.playings += 1;
        PlayingId::new(NonZeroU64::new(self.playings).unwrap())
    }

    pub fn load(&mut self, item: Item, play: bool) -> PlayingId {
        let id = self.new_playing();
        self.session(|session, now| session.load(id, item, play, now));
        id
    }

    pub fn set_next(&mut self, after: PlayingId, item: Item) -> Result<PlayingId, NotCurrent> {
        let id = self.new_playing();
        self.session(|session, now| session.set_next(after, id, item, now)).map(|()| id)
    }

    pub fn clear_next(&mut self, after: PlayingId) -> Result<(), NotCurrent> {
        self.session(|session, now| session.clear_next(after, now))
    }

    pub fn seek(&mut self, playing: PlayingId, position: Duration) -> Result<(), NotCurrent> {
        self.session(|session, now| session.seek(playing, position, now))
    }

    pub fn play(&mut self) {
        self.session(Session::play);
    }

    pub fn pause(&mut self) {
        self.session(Session::pause);
    }

    pub fn stop(&mut self) {
        self.session(Session::stop);
    }

    pub fn snapshot(&mut self) -> Snapshot {
        self.session(Session::snapshot)
    }

    pub fn phase(&mut self) -> Phase {
        self.snapshot().phase
    }

    /// The time since the studio opened.
    pub fn time(&self) -> Duration {
        self.desk.now - self.begun
    }

    /// How many frames the output has taken.
    pub fn taken(&self) -> u64 {
        self.desk.session.borrow().taken()
    }

    /// How many frames the output has taken that are not heard yet.
    pub fn held(&self) -> usize {
        self.device.len()
    }

    /// The output's device is gone.
    pub fn unplug(&mut self) {
        self.sound = None;
        self.device.clear();
        self.running = false;
        self.session(Session::detach);
    }

    /// Does everything there is to do at this moment, as the control thread and the recorder would.
    pub fn settle(&mut self) {
        loop {
            self.session(Session::tick);
            let running = self.running;
            let (opens, events, step, needs_output) = self.session(|session, now| {
                let step = session.device_step(running, now);
                (session.take_opens(), session.take_events(), step, session.needs_output())
            });
            let mut busy = !opens.is_empty() || !events.is_empty() || step.is_some() || needs_output;
            self.opening.extend(opens);
            self.events.extend(events);
            if needs_output {
                self.open_output();
            }
            match step {
                Some(DeviceStep::Start) => self.running = true,
                Some(DeviceStep::Stop) => {
                    self.running = false;
                    if let Some((_, clock)) = &self.sound {
                        clock.forget();
                    }
                }
                Some(DeviceStep::Flush) => self.device.clear(),
                None => {}
            }
            if !self.opening_stalled {
                for request in std::mem::take(&mut self.opening) {
                    busy = true;
                    self.finish_opening(request);
                }
            }
            busy |= self.record();
            if !busy {
                return;
            }
        }
    }

    fn finish_opening(&mut self, request: Open) {
        let outcome = open(&request, self.awaited.clone());
        self.session(|session, now| session.opened(&request, outcome, now));
    }

    /// Finishes the opening that has been waiting longest.
    pub fn finish_first_opening(&mut self) {
        let request = self.opening.remove(0);
        self.finish_opening(request);
    }

    /// Lets the recorder do `steps` small pieces of work, without a look at its orders after the first.
    pub fn record_steps(&mut self, steps: usize) {
        while let Some(order) = self.orders.take() {
            self.recorder.obey(order);
        }
        self.finish_record_steps(steps);
    }

    /// As [`record_steps`](Self::record_steps), for work that had begun before the latest orders came.
    pub fn finish_record_steps(&mut self, steps: usize) {
        for _ in 0..steps {
            if !self.is_stuck() {
                self.recorder.step(&self.desk);
            }
        }
    }

    /// Whether the recorder waits for bytes that do not come.
    fn is_stuck(&self) -> bool {
        let mut awaited = self.awaited.lock().unwrap();
        awaited.take_if(|bytes| self.unstuck || bytes.read_at(0, &mut []).is_err());
        awaited.is_some()
    }

    /// Lets the recorder work until it would sleep.
    fn record(&mut self) -> bool {
        let mut busy = false;
        if self.stalled {
            return false;
        }
        // A slow recorder writes a block whenever it is due one.
        let allowed = self.recorder_pace.map(|pace| self.time().as_millis() as u64 / PERIOD.as_millis() as u64 * pace);
        loop {
            if allowed.is_some_and(|allowed| self.recorder_steps as u64 / 2 * BLOCK > allowed) {
                return busy;
            }
            if self.is_stuck() {
                return busy;
            }
            while let Some(order) = self.orders.take() {
                busy = true;
                self.recorder.obey(order);
            }
            match self.recorder.step(&self.desk) {
                Step::Worked => {
                    busy = true;
                    self.recorder_steps += 1;
                }
                Step::Full(_) | Step::Idle => return busy,
            }
        }
    }

    fn open_output(&mut self) {
        if self.no_output {
            self.session(|session, now| session.output_failed(OutputError::new("there is none"), now));
            return;
        }
        let latency = Duration::from_secs(self.latency_frames as u64) / RATE;
        let spec = StreamSpec { sample_rate: RATE, channels: 1, latency };
        let clock = Arc::new(HeardClock::new(RATE));
        let frames = duration_to_frames(self.config.buffer + latency, RATE) as usize;
        let (writer, reader, editor) = tape(1, frames);
        let volume = Arc::new(Volume::new(1.0));
        self.sound =
            Some((SoundSource::new(spec, reader, clock.clone(), volume, OutputAlarm::new(|| {})), clock.clone()));
        self.session(|session, now| session.attach(spec, writer, editor, clock, now));
    }

    /// Lets one period pass.
    pub fn pass(&mut self) {
        self.settle();
        if self.running {
            let mut period = vec![0.0; PERIOD_FRAMES];
            while self.device.len() < self.latency_frames.max(PERIOD_FRAMES) {
                let held = Duration::from_secs(self.device.len() as u64) / RATE;
                let (sound, _) = self.sound.as_mut().expect("a running output has a source");
                sound.fill(&mut period, self.desk.now + held - self.early);
                self.device.extend(&period);
            }
            self.heard.extend(self.device.drain(..PERIOD_FRAMES).map(Heard::from_sample));
        } else {
            self.heard.extend([Heard::Silence; PERIOD_FRAMES]);
        }
        self.desk.now += PERIOD;
        self.settle();
    }

    pub fn pass_time(&mut self, time: Duration) {
        for _ in 0..time.as_millis() / PERIOD.as_millis() {
            self.pass();
        }
    }

    /// Lets time pass until `condition` holds.
    pub fn pass_until(&mut self, mut condition: impl FnMut(&mut Self) -> bool) {
        for _ in 0..60_000 {
            if condition(self) {
                return;
            }
            self.pass();
        }
        panic!("it never came to that");
    }

    /// What was heard, without the silence before the first and after the last sound.
    pub fn sound(&self) -> &[Heard] {
        let is_sound = |heard: &Heard| *heard != Heard::Silence;
        let Some(first) = self.heard.iter().position(is_sound) else { return &[] };
        let last = self.heard.iter().rposition(is_sound).unwrap_or(first);
        &self.heard[first..=last]
    }

    /// The events that are about playings.
    pub fn story(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|event| match event {
                Event::Opened { playing, .. } => Some(format!("opened {}", playing.get())),
                Event::Started { playing } => Some(format!("started {}", playing.get())),
                Event::Ended { playing } => Some(format!("ended {}", playing.get())),
                Event::Failed { playing, .. } => Some(format!("failed {}", playing.get())),
                Event::StateChanged { .. } => None,
            })
            .collect()
    }
}

/// Frames `range` of media `number`, as they are heard.
pub(crate) fn frames(number: u64, range: std::ops::Range<u64>) -> Vec<Heard> {
    range.map(|frame| Heard::Frame(number, frame)).collect()
}

fn open(request: &Open, awaited: Awaited) -> Result<Voice, MediaError> {
    let bytes = request.item.origin.source();
    if !request.cancel.watch(&bytes) {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    let index = bytes.open()?;
    let media = MEDIA.with_borrow(|media| media[index as usize]);
    if media.unopenable {
        return Err(MediaError::Unsupported("as asked for".into()));
    }
    Voice::new(request.id, Box::new(TestReader::new(media, bytes, awaited)), request.item.start)
}

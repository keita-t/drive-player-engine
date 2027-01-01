//! The engine as a whole, with its threads and real media: what comes out of the output.

mod common;

use std::{
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use common::{Accuracy, Fixture, cleanness, fixtures, largest_difference, read_from, signal};
use drive_player_engine::{
    AudioOutput, AudioStream, ByteOrigin, ByteSource, Config, Engine, Event, Item, LocalFile, OutputError, Phase,
    PlaybackError, SoundSource, StreamSpec,
};
use drive_player_engine_ffmpeg::FfmpegOpener;

const LONG: Duration = Duration::from_secs(20);

fn stereo(sample_rate: u32) -> StreamSpec {
    StreamSpec { sample_rate, channels: 2, latency: Duration::from_millis(10) }
}

/// An output that takes sound as fast as it comes, or as fast as it would be heard, and keeps it.
struct Recording {
    spec: StreamSpec,
    real_time: bool,
    heard: Arc<Mutex<Vec<f32>>>,
}

impl AudioOutput for Recording {
    fn spec(&mut self) -> Result<StreamSpec, OutputError> {
        Ok(self.spec)
    }

    fn open(&mut self, mut sound: SoundSource) -> Result<Box<dyn AudioStream>, OutputError> {
        let (running, closed) = (Arc::new(Mutex::new(false)), Arc::new(AtomicBool::new(false)));
        let (is_running, is_closed) = (running.clone(), closed.clone());
        let (heard, spec, real_time) = (self.heard.clone(), self.spec, self.real_time);
        let thread = thread::spawn(move || {
            let mut period = vec![0.0; 480 * usize::from(spec.channels)];
            let length = Duration::from_secs(480) / spec.sample_rate;
            let mut due = Instant::now();
            while !is_closed.load(Ordering::Relaxed) {
                let taken = {
                    let running = is_running.lock().unwrap();
                    if *running { sound.fill(&mut period, due.max(Instant::now())) } else { 0 }
                };
                heard.lock().unwrap().extend_from_slice(&period[..taken * usize::from(spec.channels)]);
                if real_time {
                    due = (due + length).max(Instant::now());
                    thread::sleep(due - Instant::now());
                } else if taken == 0 {
                    thread::sleep(Duration::from_millis(1));
                }
            }
        });
        Ok(Box::new(RecordingStream { running, closed, thread: Some(thread) }))
    }
}

struct RecordingStream {
    running: Arc<Mutex<bool>>,
    closed: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl AudioStream for RecordingStream {
    fn start(&mut self) -> Result<(), OutputError> {
        *self.running.lock().unwrap() = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        *self.running.lock().unwrap() = false;
        Ok(())
    }
}

impl Drop for RecordingStream {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

/// An engine that plays into memory.
struct Player {
    engine: Engine,
    events: mpsc::Receiver<Event>,
    heard: Arc<Mutex<Vec<f32>>>,
}

impl Player {
    fn new(sample_rate: u32, real_time: bool) -> Self {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let output = Recording { spec: stereo(sample_rate), real_time, heard: heard.clone() };
        let (sender, events) = mpsc::channel();
        let engine = Engine::new(Config::default(), FfmpegOpener, output, move |event| {
            let _ = sender.send(event);
        });
        Self { engine, events, heard }
    }

    fn wait_for(&self, mut wanted: impl FnMut(&Event) -> bool) -> Event {
        let deadline = Instant::now() + LONG;
        loop {
            let event = self.events.recv_timeout(deadline - Instant::now()).expect("it never happened");
            if wanted(&event) {
                return event;
            }
        }
    }

    fn wait_for_phase(&self, wanted: Phase) {
        self.wait_for(|event| matches!(event, Event::StateChanged { phase, .. } if *phase == wanted));
    }

    /// Plays two files, one after the other, and returns everything that was heard.
    ///
    /// Nothing is heard before both are open. An output that takes sound as fast as it comes would be through with the
    /// first one before the second can follow it.
    fn play_both(&self, files: [LocalFile; 2]) -> Vec<f32> {
        let [first, second] = files.map(Item::new);
        let playing = self.engine.load(first, false);
        let next = self.engine.set_next(playing, second).unwrap();
        self.wait_for(|event| matches!(event, Event::Opened { playing, .. } if *playing == next));
        self.engine.play();
        self.wait_for_phase(Phase::Ended);
        self.heard.lock().unwrap().clone()
    }
}

/// The two halves of the signal in every format that has both.
fn halves() -> Vec<(Fixture, Fixture)> {
    let fixtures = fixtures();
    let first = |fixture: &&Fixture| fixture.file.contains("-a.");
    let second =
        |first: &Fixture| fixtures.iter().find(|other| other.file == first.file.replace("-a.", "-b.")).cloned();
    fixtures.iter().filter(first).map(|first| (first.clone(), second(first).unwrap())).collect()
}

#[test]
fn two_halves_make_the_whole_again_in_every_format() {
    for (first, second) in halves() {
        let heard = Player::new(first.rate, false).play_both([first.origin(), second.origin()]);
        let decoded = [&first, &second].map(|half| read_from(&mut *half.open(), 0).unwrap()).concat();
        assert!(heard == decoded, "{} and its other half: something was added, lost or changed", first.file);

        // Where they meet it is as close to the uncut signal as a codec is that knows only one of them.
        let whole = signal(first.rate, 0, first.frames + second.frames);
        let seam = (first.frames as usize - 200) * 2..(first.frames as usize + 200) * 2;
        match first.accuracy {
            Accuracy::Exact => assert!(largest_difference(&heard, &whole) < 1e-4, "{}", first.file),
            _ => {
                let cleanness = cleanness(&heard[seam.clone()], &whole[seam]);
                assert!(cleanness > 15.0, "{}: only {cleanness:.1} dB clean at the seam", first.file);
            }
        }
    }
}

#[test]
fn two_halves_make_the_whole_again_at_another_rate() {
    for (first, second) in halves().into_iter().filter(|(first, _)| first.accuracy == Accuracy::Exact) {
        let heard = Player::new(48_000, false).play_both([first.origin(), second.origin()]);
        let frames = ((first.frames + second.frames) * 48_000).div_ceil(u64::from(first.rate));
        assert_eq!(heard.len() as u64 / 2, frames, "{}", first.file);
        // The ends of the signal are not the ends of a wave, and ring. In between there is nothing to hear of the seam.
        let whole = signal(48_000, 0, frames);
        let inside = 200..heard.len() - 200;
        let worst = largest_difference(&heard[inside.clone()], &whole[inside]);
        assert!(worst < 1e-4, "{}: off by {worst}", first.file);
    }
}

#[test]
fn a_change_of_rate_leaves_no_gap_either() {
    let halves = halves();
    let of = |name: &str| halves.iter().find(|(first, _)| first.file.starts_with(name)).cloned().unwrap();
    let (flac, opus) = (of("flac").0, of("opus").1);
    let heard = Player::new(48_000, false).play_both([flac.origin(), opus.origin()]);
    let converted = (flac.frames * 48_000).div_ceil(44_100);
    assert_eq!(heard.len() as u64 / 2, converted + opus.frames);
}

#[test]
fn positions_keep_real_time() {
    let player = Player::new(48_000, true);
    let (first, second) = halves().swap_remove(0);
    let playing = player.engine.load(Item::new(first.origin()), true);
    player.engine.set_next(playing, Item::new(second.origin())).unwrap();
    player.wait_for(|event| matches!(event, Event::Started { .. }));

    let reference = player.engine.snapshot();
    while reference.taken_at.elapsed() < Duration::from_millis(400) {
        thread::sleep(Duration::from_millis(7));
        let snapshot = player.engine.snapshot();
        let expected = reference.position + (snapshot.taken_at - reference.taken_at);
        let off = snapshot.position.abs_diff(expected);
        // This output's own pace varies by what the system makes of a sleep.
        assert!(off < Duration::from_millis(15), "{off:?} off after {expected:?}");
    }
    player.wait_for_phase(Phase::Ended);
}

/// Bytes that never come, until they are cancelled.
#[derive(Default)]
struct Stuck {
    cancelled: Mutex<bool>,
    changed: Condvar,
}

impl ByteSource for Stuck {
    fn open(&self) -> io::Result<u64> {
        Ok(1_000_000)
    }

    fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
        let mut cancelled = self.cancelled.lock().unwrap();
        while !*cancelled {
            cancelled = self.changed.wait(cancelled).unwrap();
        }
        Err(io::ErrorKind::Interrupted.into())
    }

    fn cancel(&self) {
        *self.cancelled.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

struct StuckOrigin;

impl ByteOrigin for StuckOrigin {
    fn source(&self) -> Arc<dyn ByteSource> {
        Arc::new(Stuck::default())
    }
}

#[test]
fn nobody_waits_for_bytes_that_do_not_come() {
    let player = Player::new(44_100, false);
    let begun = Instant::now();
    let stuck = player.engine.load(Item::new(StuckOrigin), true);
    player.engine.seek(stuck, Duration::from_secs(1)).unwrap();
    player.engine.pause();
    player.engine.play();
    assert_eq!(player.engine.snapshot().phase, Phase::Buffering);
    assert_eq!(player.engine.snapshot().position, Duration::from_secs(1));

    // Another item is heard at once, and the engine can be let go of at any time.
    let (first, _) = halves().swap_remove(0);
    let playing = player.engine.load(Item::new(first.origin()), true);
    player.wait_for(|event| matches!(event, Event::Started { playing: started } if *started == playing));
    player.engine.load(Item::new(StuckOrigin), true);
    drop(player);
    assert!(begun.elapsed() < Duration::from_secs(5), "it took {:?}", begun.elapsed());
}

#[test]
fn a_host_may_answer_from_within_the_observer() {
    let engine: Arc<Mutex<Option<Engine>>> = Arc::default();
    let (sender, done) = mpsc::channel();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let output = Recording { spec: stereo(44_100), real_time: false, heard: heard.clone() };
    let (host, mut left) = (engine.clone(), 6);
    let (first, _) = halves().swap_remove(0);
    let file = first.origin();
    let observer = move |event| match event {
        Event::Started { playing } if left > 1 => {
            host.lock().unwrap().as_ref().unwrap().set_next(playing, Item::new(file.clone())).unwrap();
        }
        Event::Ended { .. } => {
            left -= 1;
            if left == 0 {
                sender.send(()).unwrap();
            }
        }
        _ => {}
    };
    *engine.lock().unwrap() = Some(Engine::new(Config::default(), FfmpegOpener, output, observer));
    engine.lock().unwrap().as_ref().unwrap().load(Item::new(first.origin()), true);
    done.recv_timeout(LONG).unwrap();
    assert_eq!(heard.lock().unwrap().len() as u64, 6 * 2 * first.frames);
}

#[test]
fn a_file_that_is_not_there_is_a_failure() {
    let player = Player::new(44_100, false);
    player.engine.load(Item::new(LocalFile("/nonexistent/music.flac".into())), true);
    let event = player.wait_for(|event| matches!(event, Event::Failed { .. }));
    let Event::Failed { error: PlaybackError::Media(error), .. } = event else { panic!("{event:?}") };
    assert!(error.to_string().starts_with("the bytes could not be read"), "{error}");
}

/// Where an engine is found once there is one.
type Slot = Arc<Mutex<Option<Arc<Engine>>>>;

/// Bytes whose cancelling and closing ask the engine something, as a host's might that has a lock of its own.
struct Asking {
    engine: Slot,
    asked: Arc<Mutex<u32>>,
}

impl Asking {
    fn ask(&self) {
        let engine = self.engine.lock().unwrap().clone();
        if let Some(engine) = engine {
            engine.snapshot();
            *self.asked.lock().unwrap() += 1;
        }
    }
}

impl ByteSource for Asking {
    fn open(&self) -> io::Result<u64> {
        Err(io::ErrorKind::NotFound.into())
    }

    fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::NotFound.into())
    }

    fn cancel(&self) {
        self.ask();
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.ask();
    }
}

struct AskingOrigin(Slot, Arc<Mutex<u32>>);

impl AskingOrigin {
    fn asking(&self) -> Asking {
        Asking { engine: self.0.clone(), asked: self.1.clone() }
    }
}

impl ByteOrigin for AskingOrigin {
    fn source(&self) -> Arc<dyn ByteSource> {
        Arc::new(self.asking())
    }
}

impl Drop for AskingOrigin {
    fn drop(&mut self) {
        self.asking().ask();
    }
}

#[test]
fn an_item_that_is_refused_may_call_the_engine_back() {
    let (slot, asked) = (Slot::default(), Arc::new(Mutex::new(0)));
    let output = Recording { spec: stereo(44_100), real_time: false, heard: Arc::default() };
    let engine = Arc::new(Engine::new(Config::default(), FfmpegOpener, output, |_| ()));
    *slot.lock().unwrap() = Some(engine.clone());
    let old = engine.load(Item::new(StuckOrigin), true);
    engine.load(Item::new(StuckOrigin), true);
    let (sender, done) = mpsc::channel();
    let item = Item::new(AskingOrigin(slot.clone(), asked.clone()));
    thread::spawn(move || sender.send(engine.set_next(old, item).is_err()).unwrap());
    assert!(done.recv_timeout(LONG / 4).expect("it is stuck"), "it is not the current one any more");
    assert!(*asked.lock().unwrap() > 0);
    *slot.lock().unwrap() = None;
}

#[test]
fn letting_go_of_an_item_may_call_the_engine_back() {
    let (slot, asked) = (Arc::default(), Arc::default());
    let output = Recording { spec: stereo(44_100), real_time: false, heard: Arc::default() };
    let (sender, events) = mpsc::channel();
    let engine = Arc::new(Engine::new(Config::default(), FfmpegOpener, output, move |event| {
        let _ = sender.send(event);
    }));
    *Mutex::lock(&slot).unwrap() = Some(engine.clone());
    const ITEMS: u32 = 20;
    for _ in 0..ITEMS {
        engine.load(Item::new(AskingOrigin(Arc::clone(&slot), Arc::clone(&asked))), true);
    }
    engine.stop();
    while !matches!(events.recv_timeout(LONG).expect("it is stuck"), Event::StateChanged { phase: Phase::Idle, .. }) {}
    // Each of them asks at least once, when it is let go of, on whichever thread was busy with it.
    let deadline = Instant::now() + LONG;
    while *Mutex::lock(&asked).unwrap() < ITEMS {
        assert!(Instant::now() < deadline, "not every item was let go of");
        thread::sleep(Duration::from_millis(1));
    }
    *Mutex::lock(&slot).unwrap() = None;
}

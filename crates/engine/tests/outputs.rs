//! The engine with outputs that come and go, on its own threads.

use std::{
    io,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use drive_player_engine::{
    AudioOutput, AudioReader, AudioStream, ByteOrigin, ByteSource, Config, Engine, Event, Item, Length, MediaError,
    MediaInfo, MediaOpener, OutputAlarm, OutputError, PcmBlock, Phase, Seeking, SoundSource, Speaker, StreamSpec,
};

/// Bytes and media that are never there. Before it is opened, an item needs an output already.
struct Nothing;

impl ByteOrigin for Nothing {
    fn source(&self) -> Arc<dyn ByteSource> {
        Arc::new(Self)
    }
}

impl ByteSource for Nothing {
    fn open(&self) -> io::Result<u64> {
        std::thread::sleep(Duration::from_secs(3_600));
        Ok(0)
    }

    fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

impl MediaOpener for Nothing {
    fn open(&self, _: Arc<dyn ByteSource>, _: u64) -> Result<Box<dyn AudioReader>, MediaError> {
        Err(MediaError::Unsupported("there is none".into()))
    }
}

/// An output that keeps the alarm of every stream, and says when one was opened.
struct Alarmed {
    alarms: Arc<Mutex<Vec<OutputAlarm>>>,
    opened: mpsc::Sender<usize>,
}

struct Silent;

impl AudioStream for Silent {
    fn start(&mut self) -> Result<(), OutputError> {
        Ok(())
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

impl AudioOutput for Alarmed {
    fn spec(&mut self) -> Result<StreamSpec, OutputError> {
        Ok(StreamSpec { sample_rate: 48_000, channels: 2, latency: Duration::ZERO })
    }

    /// The second stream breaks at once, and only then the first one's alarm comes again. While this has not returned the
    /// engine can see to neither.
    fn open(&mut self, sound: SoundSource) -> Result<Box<dyn AudioStream>, OutputError> {
        let mut alarms = self.alarms.lock().unwrap();
        alarms.push(sound.alarm());
        if let [first, second] = alarms.as_slice() {
            second.stream_lost();
            first.stream_lost();
        }
        self.opened.send(alarms.len()).unwrap();
        Ok(Box::new(Silent))
    }
}

#[test]
fn a_late_alarm_of_an_old_stream_does_not_hide_the_one_of_the_next() {
    let alarms: Arc<Mutex<Vec<OutputAlarm>>> = Arc::default();
    let (sender, opened) = mpsc::channel();
    let output = Alarmed { alarms: alarms.clone(), opened: sender };
    let engine = Engine::new(Config::default(), Nothing, output, |_| ());
    let wait = || opened.recv_timeout(Duration::from_secs(10)).expect("no stream was opened");
    engine.load(Item::new(Nothing), true);
    assert_eq!(wait(), 1);
    alarms.lock().unwrap()[0].stream_lost();
    assert_eq!((wait(), wait()), (2, 3));
}

/// Ten seconds of sound whose every sample says which frame it is of.
struct Counting;

const RATE: u32 = 48_000;

/// How many frames the outputs below take at once.
const TAKEN: usize = RATE as usize / 5;

impl ByteOrigin for Counting {
    fn source(&self) -> Arc<dyn ByteSource> {
        Arc::new(Self)
    }
}

impl ByteSource for Counting {
    fn open(&self) -> io::Result<u64> {
        Ok(0)
    }

    fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

impl MediaOpener for Counting {
    fn open(&self, _: Arc<dyn ByteSource>, _: u64) -> Result<Box<dyn AudioReader>, MediaError> {
        let info = MediaInfo {
            container: "test".into(),
            codec: "count".into(),
            sample_rate: RATE,
            speakers: vec![Speaker::FrontLeft, Speaker::FrontRight],
            bits_per_sample: None,
            bit_rate: None,
            length: Length::Exact(10 * u64::from(RATE)),
            seeking: Seeking::Direct,
        };
        Ok(Box::new(Counter { info, at: 0 }))
    }
}

struct Counter {
    info: MediaInfo,
    at: u64,
}

impl AudioReader for Counter {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn seek(&mut self, frame: u64) -> Result<u64, MediaError> {
        self.at = frame;
        Ok(frame)
    }

    fn read(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError> {
        let end = (self.at + 1_000).min(10 * u64::from(RATE));
        block.samples.clear();
        block.samples.extend((self.at..end).flat_map(|frame| [frame as f32; 2]));
        self.at = end;
        Ok(!block.samples.is_empty())
    }
}

/// An output whose first stream breaks before anything of it is heard, and which keeps the engine busy for a while then.
/// Of every stream it tells the first sample.
struct BreakingAtOnce {
    streams: u32,
    first_samples: mpsc::Sender<f32>,
}

struct Breaking {
    sound: SoundSource,
    breaks: bool,
    first_samples: mpsc::Sender<f32>,
}

impl AudioStream for Breaking {
    fn start(&mut self) -> Result<(), OutputError> {
        let mut samples = [0.0; 2 * TAKEN];
        self.sound.fill(&mut samples, Instant::now() + Duration::from_millis(20));
        self.first_samples.send(samples[0]).unwrap();
        if self.breaks {
            self.sound.alarm().stream_lost();
            std::thread::sleep(Duration::from_millis(120));
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

impl AudioOutput for BreakingAtOnce {
    fn spec(&mut self) -> Result<StreamSpec, OutputError> {
        Ok(StreamSpec { sample_rate: RATE, channels: 2, latency: Duration::from_millis(200) })
    }

    fn open(&mut self, sound: SoundSource) -> Result<Box<dyn AudioStream>, OutputError> {
        self.streams += 1;
        Ok(Box::new(Breaking { sound, breaks: self.streams == 1, first_samples: self.first_samples.clone() }))
    }
}

#[test]
fn no_more_is_skipped_than_a_broken_stream_had_taken() {
    let (sender, first_samples) = mpsc::channel();
    let output = BreakingAtOnce { streams: 0, first_samples: sender };
    let engine = Engine::new(Config::default(), Counting, output, |_| ());
    engine.load(Item::new(Counting), true);
    let wait = || first_samples.recv_timeout(Duration::from_secs(10)).expect("no stream was started");
    assert_eq!(wait(), 0.0);
    assert!((0.0..=TAKEN as f32).contains(&wait()));
}

/// An output whose first stream cannot be started, the first time or when it is to go on, and takes its time to go away.
/// It notices only after it took sound, and not at once.
struct Unstartable {
    streams: u32,
    /// How often its first stream can be started.
    starts: u32,
    first_samples: mpsc::Sender<f32>,
}

struct Starting {
    sound: SoundSource,
    starts: Option<u32>,
    first_samples: mpsc::Sender<f32>,
}

impl AudioStream for Starting {
    fn start(&mut self) -> Result<(), OutputError> {
        if let Some(starts) = self.starts.as_mut().filter(|starts| **starts > 0) {
            *starts -= 1;
            return Ok(());
        }
        let mut samples = [0.0; 2 * TAKEN];
        self.sound.fill(&mut samples, Instant::now() + Duration::from_millis(20));
        self.first_samples.send(samples[0]).unwrap();
        if self.starts.is_none() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(60));
        Err(OutputError::new("it does not start"))
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        if self.starts.is_some() {
            std::thread::sleep(Duration::from_millis(120));
        }
    }
}

impl AudioOutput for Unstartable {
    fn spec(&mut self) -> Result<StreamSpec, OutputError> {
        Ok(StreamSpec { sample_rate: RATE, channels: 2, latency: Duration::from_millis(200) })
    }

    fn open(&mut self, sound: SoundSource) -> Result<Box<dyn AudioStream>, OutputError> {
        self.streams += 1;
        let starts = (self.streams == 1).then_some(self.starts);
        Ok(Box::new(Starting { sound, starts, first_samples: self.first_samples.clone() }))
    }
}

#[test]
fn a_stream_that_does_not_start_is_replaced_if_it_ever_worked() {
    for starts in [0, 1] {
        let ((sender, first_samples), (told, events)) = (mpsc::channel(), mpsc::channel());
        let output = Unstartable { streams: 0, starts, first_samples: sender };
        let engine = Engine::new(Config::default(), Counting, output, move |event| told.send(event).unwrap());
        let wait_for = |wanted: Phase, playing: bool| loop {
            let event = events.recv_timeout(Duration::from_secs(10)).expect("it never came to that");
            if matches!(event, Event::StateChanged { phase, play_requested } if (phase, play_requested) == (wanted, playing))
            {
                break;
            }
        };
        let wait = || first_samples.recv_timeout(Duration::from_secs(10)).expect("no stream was started");
        let playing = engine.load(Item::new(Counting), true);
        wait_for(Phase::Ready, true);
        if starts == 0 {
            // So the playing fails, and can be tried again.
            assert_eq!(wait(), 0.0);
            wait_for(Phase::Failed, true);
            engine.seek(playing, engine.snapshot().position).unwrap();
        } else {
            engine.pause();
            wait_for(Phase::Ready, false);
            engine.play();
            assert_eq!(wait(), 0.0);
        }
        assert!((0.0..=TAKEN as f32).contains(&wait()), "after {starts} starts");
    }
}

/// An output that says when its stream was told to stop.
struct Stoppable(mpsc::Sender<Instant>);

struct Stopping(mpsc::Sender<Instant>);

impl AudioStream for Stopping {
    fn start(&mut self) -> Result<(), OutputError> {
        Ok(())
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        let _ = self.0.send(Instant::now());
        Ok(())
    }
}

impl AudioOutput for Stoppable {
    fn spec(&mut self) -> Result<StreamSpec, OutputError> {
        Ok(StreamSpec { sample_rate: RATE, channels: 2, latency: Duration::ZERO })
    }

    fn open(&mut self, _: SoundSource) -> Result<Box<dyn AudioStream>, OutputError> {
        Ok(Box::new(Stopping(self.0.clone())))
    }
}

#[test]
fn a_host_that_takes_its_time_over_an_event_does_not_keep_the_output_running() {
    let ((sender, stopped), (told, ready)) = (mpsc::channel(), mpsc::channel());
    let engine = Engine::new(Config::default(), Counting, Stoppable(sender), move |event| {
        if let Event::StateChanged { phase: Phase::Ready, play_requested: true } = event {
            told.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    engine.load(Item::new(Counting), true);
    ready.recv_timeout(Duration::from_secs(10)).expect("it never was ready");
    // Time for the stream to be started.
    std::thread::sleep(Duration::from_millis(100));
    let paused = Instant::now();
    engine.pause();
    let took = stopped.recv_timeout(Duration::from_secs(10)).expect("it was never stopped") - paused;
    assert!(took < Duration::from_millis(500), "it took {took:?}");
}

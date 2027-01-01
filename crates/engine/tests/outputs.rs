//! The engine with outputs that come and go, on its own threads.

use std::{
    io,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use drive_player_engine::{
    AudioOutput, AudioReader, AudioStream, ByteOrigin, ByteSource, Config, Engine, Event, Item, Length, MediaError,
    MediaInfo, MediaOpener, OutputAlarm, OutputError, PcmBlock, Phase, SoundSource, Speaker, StreamSpec,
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

    fn open(&mut self, sound: SoundSource) -> Result<Box<dyn AudioStream>, OutputError> {
        let mut alarms = self.alarms.lock().unwrap();
        alarms.push(sound.alarm());
        self.opened.send(alarms.len()).unwrap();
        Ok(Box::new(Silent))
    }
}

#[test]
fn a_late_alarm_of_an_old_stream_does_not_hide_the_one_of_the_next() {
    let alarms: Arc<Mutex<Vec<OutputAlarm>>> = Arc::default();
    let (sender, opened) = mpsc::channel();
    let output = Alarmed { alarms: alarms.clone(), opened: sender };
    // While the observer is called, the engine cannot see to either alarm.
    let raising = alarms.clone();
    let observer = move |event| {
        if let Event::StateChanged { play_requested: false, .. } = event {
            let alarms = raising.lock().unwrap();
            alarms[1].stream_lost();
            alarms[0].stream_lost();
        }
    };
    let engine = Engine::new(Config::default(), Nothing, output, observer);
    let wait = || opened.recv_timeout(Duration::from_secs(10)).expect("no stream was opened");
    engine.load(Item::new(Nothing), true);
    assert_eq!(wait(), 1);
    alarms.lock().unwrap()[0].stream_lost();
    assert_eq!(wait(), 2);
    engine.pause();
    assert_eq!(wait(), 3);
}

/// Ten seconds of sound whose every sample says which frame it is of.
struct Counting;

const RATE: u32 = 48_000;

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
        block.start = self.at;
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
        let mut samples = [0.0; 2 * RATE as usize / 5];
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
fn what_a_broken_stream_never_played_is_not_skipped_however_late_that_is_seen_to() {
    let (sender, first_samples) = mpsc::channel();
    let output = BreakingAtOnce { streams: 0, first_samples: sender };
    let engine = Engine::new(Config::default(), Counting, output, |_| ());
    engine.load(Item::new(Counting), true);
    let wait = || first_samples.recv_timeout(Duration::from_secs(10)).expect("no stream was started");
    assert_eq!((wait(), wait()), (0.0, 0.0));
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
        let mut samples = [0.0; 2 * RATE as usize / 5];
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
fn what_a_stream_took_that_did_not_start_is_not_skipped() {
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
            // It never worked. So the playing fails, and another try begins with the same frame.
            assert_eq!(wait(), 0.0);
            wait_for(Phase::Failed, true);
            let position = engine.snapshot().position;
            assert_eq!(position, Duration::ZERO);
            engine.seek(playing, position).unwrap();
        } else {
            engine.pause();
            wait_for(Phase::Ready, false);
            std::thread::sleep(Duration::from_millis(50));
            engine.play();
            assert_eq!(wait(), 0.0);
        }
        assert_eq!(wait(), 0.0, "after {starts} starts");
    }
}

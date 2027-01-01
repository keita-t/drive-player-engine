//! The engine with outputs that come and go, on its own threads.

use std::{
    io,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use drive_player_engine::{
    AudioOutput, AudioReader, AudioStream, ByteOrigin, ByteSource, Config, Engine, Event, Item, MediaError,
    MediaOpener, OutputAlarm, OutputError, SoundSource, StreamSpec,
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

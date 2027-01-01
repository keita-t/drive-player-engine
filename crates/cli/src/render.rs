//! An output that writes into a file what others would play.

use std::{
    fs::File,
    io::{self, BufWriter, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use drive_player_engine::{AudioOutput, AudioStream, OutputError, SoundSource, StreamSpec};

const SPEC: StreamSpec = StreamSpec { sample_rate: 48_000, channels: 2, latency: Duration::from_millis(10) };
const PERIOD_FRAMES: usize = 480;

/// Writes a WAV file of 32-bit float samples, as fast as the sound comes.
pub struct WavOutput {
    path: PathBuf,
    outcome: Outcome,
}

impl WavOutput {
    pub fn new(path: &str) -> Self {
        Self { path: path.into(), outcome: Outcome::default() }
    }

    /// What became of the file, which is settled only when the output is gone.
    pub fn outcome(&self) -> Outcome {
        self.outcome.clone()
    }
}

/// Why the file could not be written, if it could not.
#[derive(Clone, Default)]
pub struct Outcome(Arc<Mutex<Option<String>>>);

impl Outcome {
    pub fn check(&self) -> Result<(), OutputError> {
        let failure = self.0.lock().unwrap().clone();
        failure.map_or(Ok(()), |failure| Err(OutputError::new(format!("the file could not be written: {failure}"))))
    }
}

impl AudioOutput for WavOutput {
    fn spec(&mut self) -> Result<StreamSpec, OutputError> {
        // The engine asks for another stream when one broke. This one would break as well.
        self.outcome.check()?;
        Ok(SPEC)
    }

    fn open(&mut self, sound: SoundSource) -> Result<Box<dyn AudioStream>, OutputError> {
        let file = File::create(&self.path).map_err(OutputError::new)?;
        let state = Arc::new((Mutex::new(State::Stopped), Condvar::new()));
        let (writing, outcome, alarm) = (state.clone(), self.outcome.clone(), sound.alarm());
        let thread = thread::spawn(move || {
            if let Err(error) = write(&writing, sound, file) {
                *outcome.0.lock().unwrap() = Some(error.to_string());
                alarm.stream_lost();
            }
        });
        Ok(Box::new(WavStream { state, thread: Some(thread) }))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Stopped,
    Running,
    Closed,
}

struct WavStream {
    state: Arc<(Mutex<State>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl WavStream {
    fn set(&self, state: State) {
        *self.state.0.lock().unwrap() = state;
        self.state.1.notify_all();
    }
}

impl AudioStream for WavStream {
    fn start(&mut self) -> Result<(), OutputError> {
        self.set(State::Running);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        self.set(State::Stopped);
        Ok(())
    }
}

impl Drop for WavStream {
    fn drop(&mut self) {
        self.set(State::Closed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn write(state: &(Mutex<State>, Condvar), mut sound: SoundSource, file: File) -> io::Result<()> {
    let mut file = BufWriter::new(file);
    let mut frames = 0;
    write_header(&mut file, 0)?;
    let mut period = [0.0; PERIOD_FRAMES * SPEC.channels as usize];
    loop {
        let taken = {
            let mut now = state.0.lock().unwrap();
            while *now == State::Stopped {
                now = state.1.wait(now).unwrap();
            }
            if *now == State::Closed {
                break;
            }
            sound.fill(&mut period, Instant::now())
        };
        for sample in &period[..taken * usize::from(SPEC.channels)] {
            file.write_all(&sample.to_le_bytes())?;
        }
        frames += taken as u64;
        data_size(frames)?;
        if taken < PERIOD_FRAMES {
            // The decoder is behind. Waiting for it is not silence that anyone would have heard.
            thread::sleep(Duration::from_millis(1));
        }
    }
    file.seek(SeekFrom::Start(0))?;
    write_header(&mut file, data_size(frames)?)?;
    file.flush()
}

/// How many bytes a frame takes.
const FRAME_SIZE: u32 = SPEC.channels as u32 * 4;

/// How many bytes `frames` frames take, as far as the header can say that.
fn data_size(frames: u64) -> io::Result<u32> {
    u32::try_from(frames * u64::from(FRAME_SIZE))
        .ok()
        .filter(|size| size.checked_add(36).is_some())
        .ok_or_else(|| io::Error::new(io::ErrorKind::FileTooLarge, "a WAV file holds no more than 4 GiB"))
}

/// The header of a file with `size` bytes of sound.
fn write_header(file: &mut impl Write, size: u32) -> io::Result<()> {
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + size).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16_u32.to_le_bytes())?;
    file.write_all(&3_u16.to_le_bytes())?; // IEEE float
    file.write_all(&SPEC.channels.to_le_bytes())?;
    file.write_all(&SPEC.sample_rate.to_le_bytes())?;
    file.write_all(&(SPEC.sample_rate * FRAME_SIZE).to_le_bytes())?;
    file.write_all(&(FRAME_SIZE as u16).to_le_bytes())?;
    file.write_all(&32_u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&size.to_le_bytes())
}

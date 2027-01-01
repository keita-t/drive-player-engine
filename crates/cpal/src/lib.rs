//! An [`AudioOutput`] for desktop systems, on the device the system uses by default.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use cpal::{
    BufferSize, Device, ErrorKind, FromSample, OutputCallbackInfo, SampleFormat, SizedSample, Stream, StreamConfig,
    SupportedBufferSize, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use drive_player_engine::{AudioOutput, AudioStream, OutputError, SoundSource, StreamSpec};

/// How much sound the device asks for at a time. The engine's positions do not depend on it, so it is as long as it can
/// be without a pause or a seek feeling late: the longer, the less often anything wakes up.
const PERIOD: Duration = Duration::from_millis(50);

/// Plays on the system's default output device, in the form that device prefers.
#[derive(Default)]
pub struct CpalOutput {
    device: Option<(Device, SupportedStreamConfig)>,
}

impl CpalOutput {
    /// The default device, whichever that is when something is to be played.
    pub fn new() -> Self {
        Self::default()
    }
}

impl AudioOutput for CpalOutput {
    fn spec(&mut self) -> Result<StreamSpec, OutputError> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| OutputError::new("there is no output device"))?;
        let config = device.default_output_config().map_err(OutputError::new)?;
        // The device plays one period while it takes the next.
        let latency = 2 * PERIOD;
        let spec = StreamSpec { sample_rate: config.sample_rate(), channels: config.channels(), latency };
        self.device = Some((device, config));
        Ok(spec)
    }

    fn open(&mut self, sound: SoundSource) -> Result<Box<dyn AudioStream>, OutputError> {
        let (device, config) =
            self.device.clone().ok_or_else(|| OutputError::new("its specification was not asked for"))?;
        let desk = Arc::new(Mutex::new(Desk { sound, running: false }));
        let stream = build(&device, &config, &desk)?;
        Ok(Box::new(CpalStream { device, config, desk, stream }))
    }
}

/// What the callback needs, kept outside of it so that it outlives a stream.
struct Desk {
    sound: SoundSource,
    running: bool,
}

struct CpalStream {
    device: Device,
    config: SupportedStreamConfig,
    desk: Arc<Mutex<Desk>>,
    stream: Stream,
}

impl CpalStream {
    /// Waits for a callback that is under way, if there is one.
    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl AudioStream for CpalStream {
    fn start(&mut self) -> Result<(), OutputError> {
        self.desk().running = true;
        self.stream.play().map_err(OutputError::new)
    }

    /// Not every device can pause. One that cannot goes on with silence, after the sound it still holds.
    fn stop(&mut self) -> Result<(), OutputError> {
        self.desk().running = false;
        match self.stream.pause() {
            Err(error) if error.kind() != ErrorKind::UnsupportedOperation => Err(OutputError::new(error)),
            _ => Ok(()),
        }
    }

    /// Only a new stream holds nothing of the old sound.
    fn flush(&mut self) -> Result<(), OutputError> {
        self.stream = build(&self.device, &self.config, &self.desk)?;
        Ok(())
    }
}

fn build(device: &Device, config: &SupportedStreamConfig, desk: &Arc<Mutex<Desk>>) -> Result<Stream, OutputError> {
    match config.sample_format() {
        SampleFormat::F32 => build_as::<f32>(device, config, desk),
        SampleFormat::I16 => build_as::<i16>(device, config, desk),
        SampleFormat::I32 => build_as::<i32>(device, config, desk),
        other => Err(OutputError::new(format!("the device takes only {other} samples"))),
    }
}

fn build_as<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: &SupportedStreamConfig,
    desk: &Arc<Mutex<Desk>>,
) -> Result<Stream, OutputError> {
    let period = (u128::from(config.sample_rate()) * PERIOD.as_millis() / 1_000) as u32;
    let buffer_size = match *config.buffer_size() {
        SupportedBufferSize::Range { min, max } => BufferSize::Fixed(period.clamp(min, max)),
        SupportedBufferSize::Unknown => BufferSize::Default,
    };
    let config = StreamConfig { channels: config.channels(), sample_rate: config.sample_rate(), buffer_size };
    let desk = desk.clone();
    let alarm = desk.lock().unwrap_or_else(PoisonError::into_inner).sound.alarm();
    let mut samples = Vec::new();
    let callback = move |out: &mut [T], info: &OutputCallbackInfo| {
        samples.resize(out.len(), 0.0);
        // Only a stream that is being stopped holds the desk at the same time, and then silence is right.
        match desk.try_lock() {
            Ok(mut desk) if desk.running => {
                let time = info.timestamp();
                let delay = time.playback.duration_since(time.callback);
                desk.sound.fill(&mut samples, Instant::now() + delay);
            }
            _ => samples.fill(0.0),
        }
        for (out, sample) in out.iter_mut().zip(&samples) {
            *out = T::from_sample(*sample);
        }
    };
    let failed = move |error: cpal::Error| {
        if matches!(error.kind(), ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated) {
            alarm.stream_lost();
        }
    };
    device.build_output_stream(config, callback, failed, None).map_err(OutputError::new)
}

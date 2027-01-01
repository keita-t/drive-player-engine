//! What the engine needs from whoever plays the sound: the port toward audio devices.

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{
    clock::{Gaps, HeardClock},
    tape::{Claim, TapeReader},
    time::frames_to_duration,
};

/// What sound an output takes, and how: interleaved `f32` samples, some time before they are heard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamSpec {
    /// Frames per second.
    pub sample_rate: u32,
    /// Samples per frame. Of more than two, the first two are left and right and the others stay silent.
    pub channels: u16,
    /// How much sound the stream takes as it starts, before the first of it is heard. A playing does not begin before
    /// there is that much and some more: an output that finds less would begin with a hole.
    pub latency: Duration,
}

/// **An audio device, or anything else that takes sound at its own pace.**
///
/// The output decides the rate and the channels, and the engine converts whatever it plays to them. Nobody negotiates:
/// one stream lasts across all items, which is what lets them follow each other without a gap even when their own rates
/// and channels differ.
pub trait AudioOutput: Send {
    /// What the next stream will take. Best in the rate the device runs at itself, so that no one converts twice.
    fn spec(&mut self) -> Result<StreamSpec, OutputError>;

    /// Opens a stream, not yet running, that takes its sound from `sound`, which is as was just stated.
    fn open(&mut self, sound: SoundSource) -> Result<Box<dyn AudioStream>, OutputError>;
}

/// An open stream of an [`AudioOutput`]. Used and dropped on the thread that opened it.
pub trait AudioStream {
    /// Begins, or goes on, taking sound and playing it.
    fn start(&mut self) -> Result<(), OutputError>;

    /// Stops playing and taking sound, and keeps what was taken but not heard for the next [`start`](Self::start).
    /// [`SoundSource::fill`] is not called any more once this has returned.
    ///
    /// The engine stops a stream whenever there is nothing to hear, so a stopped one should use no power.
    fn stop(&mut self) -> Result<(), OutputError>;

    /// Throws away what was taken but not heard. Called only while stopped.
    ///
    /// An output that cannot do this may leave it out. The remainder is then heard before the new sound, which a
    /// listener notices after a seek; the engine's positions stay right.
    fn flush(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

/// Why an output cannot play.
#[derive(Debug)]
pub struct OutputError(Box<dyn std::error::Error + Send + Sync>);

impl OutputError {
    /// The output's own error, or a message.
    pub fn new(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self(error.into())
    }
}

impl fmt::Display for OutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the audio output failed: {}", self.0)
    }
}

impl std::error::Error for OutputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.0)
    }
}

/// How loud the sound is played. Set by the host, read by the stream's callback.
#[derive(Debug)]
pub(crate) struct Volume(AtomicU32);

impl Volume {
    pub fn new(volume: f32) -> Self {
        Self(AtomicU32::new(volume.to_bits()))
    }

    pub fn set(&self, volume: f32) {
        self.0.store(volume.to_bits(), Ordering::Relaxed);
    }

    fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// **The engine's sound, for the stream to take.**
///
/// Made for a real-time callback: [`fill`](Self::fill) waits for nothing and allocates nothing.
pub struct SoundSource {
    spec: StreamSpec,
    reader: TapeReader,
    clock: Arc<HeardClock>,
    /// Frames of silence given out since the last sound.
    silence: u64,
    /// The interruptions so far, for the clock.
    gaps: Gaps,
    volume: Arc<Volume>,
    /// The volume the last frame was played at.
    applied: f32,
    alarm: OutputAlarm,
}

impl SoundSource {
    pub(crate) fn new(
        spec: StreamSpec,
        reader: TapeReader,
        clock: Arc<HeardClock>,
        volume: Arc<Volume>,
        alarm: OutputAlarm,
    ) -> Self {
        let applied = volume.get();
        Self { spec, reader, clock, silence: 0, gaps: Gaps::default(), volume, applied, alarm }
    }

    /// What the sound is like.
    pub fn spec(&self) -> StreamSpec {
        self.spec
    }

    /// Fills `out` with the next frames, and says how many of them there were: the rest is silence.
    ///
    /// `heard_at` is when the first of these frames will leave the speaker. It is the only thing that ties the engine's
    /// positions to real time, so they are as good as it is: the device's own timestamps are best, and "now, plus what
    /// the stream has buffered" will do.
    pub fn fill(&mut self, out: &mut [f32], heard_at: Instant) -> usize {
        let channels = usize::from(self.spec.channels);
        let claim = self.reader.read(out);
        self.keep_time(claim, out.len() / channels, heard_at);
        let (sound, silence) = out.split_at_mut(claim.frames * channels);
        silence.fill(0.0);
        self.apply_volume(sound, claim.frames);
        claim.frames
    }

    /// Tells the clock when the frames just claimed are heard, of `asked` that could have been.
    fn keep_time(&mut self, claim: Claim, asked: usize, heard_at: Instant) {
        let mut at = heard_at;
        if claim.frames == 0 {
            // The sound before this has ended when the silence that followed it began, even if the output was stopped since.
            // Saying so every time keeps the end of the last item as exact as the device is.
            let silence = frames_to_duration(self.silence, self.spec.sample_rate);
            at = heard_at.checked_sub(silence).unwrap_or(heard_at);
        } else if self.silence > 0 {
            self.gaps.add(claim.from, self.silence);
            self.silence = 0;
        }
        self.clock.record(claim.from..claim.from + claim.frames as u64, at, &self.gaps);
        self.silence += (asked - claim.frames) as u64;
    }

    /// Scales the sound. A new volume is approached over the whole run, since a sudden step would click.
    fn apply_volume(&mut self, sound: &mut [f32], frames: usize) {
        let volume = self.volume.get();
        if frames == 0 || (volume == 1.0 && self.applied == 1.0) {
            return;
        }
        let step = (volume - self.applied) / frames as f32;
        for (n, frame) in sound.chunks_exact_mut(usize::from(self.spec.channels)).enumerate() {
            let gain = self.applied + step * (n + 1) as f32;
            frame.iter_mut().for_each(|sample| *sample *= gain);
        }
        self.applied = volume;
    }

    /// The way to report that the stream broke. May be kept apart from this and used on any thread.
    pub fn alarm(&self) -> OutputAlarm {
        self.alarm.clone()
    }
}

/// Tells the engine that a stream stopped working on its own: the device was unplugged, or reset.
///
/// The engine opens a new stream, and goes on from the last sound that was heard by the time the alarm was raised. So it is
/// to be raised as soon as the loss is known. Not for the real-time callback.
#[derive(Clone)]
pub struct OutputAlarm(Arc<dyn Fn() + Send + Sync>);

impl OutputAlarm {
    pub(crate) fn new(raise: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(raise))
    }

    /// The stream this alarm came from plays nothing any more.
    pub fn stream_lost(&self) {
        (self.0)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tape::tape;

    const RATE: u32 = 1_000;

    /// Has an output take `bits` bits of sound, with silence after each to make it 30 ms, before any of it is heard. Says for
    /// each millisecond how many frames the clock says were heard, and how many it should.
    fn listen_to_bits(bits: usize, length: impl Fn(usize) -> usize) -> Vec<(u64, u64)> {
        let spec = StreamSpec { sample_rate: RATE, channels: 1, latency: Duration::ZERO };
        let (mut writer, reader, editor) = tape(1, 1_024);
        let clock = Arc::new(HeardClock::new(RATE));
        let mut sound =
            SoundSource::new(spec, reader, clock.clone(), Arc::new(Volume::new(1.0)), OutputAlarm::new(|| {}));
        writer.resume(editor.cut_unread());
        editor.open();

        let start = Instant::now() + Duration::from_secs(1);
        let (mut heard, mut frames) = (Vec::new(), 0);
        for n in 0..bits {
            let length = length(n);
            writer.write(&vec![0.5; length]).unwrap();
            sound.fill(&mut [0.0; 30], start + Duration::from_millis(30 * n as u64));
            heard.extend((0..30).map(|at| frames + at.min(length as u64)));
            frames += length as u64;
        }
        let clock = |at: usize| clock.hearing(start + Duration::from_millis(at as u64)).unwrap().frames;
        heard.into_iter().enumerate().map(|(at, heard)| (clock(at), heard)).collect()
    }

    #[test]
    fn the_clock_knows_every_interruption_that_is_still_to_be_heard() {
        for (at, (clock, heard)) in listen_to_bits(32, |n| 20 - n % 10).into_iter().enumerate() {
            assert_eq!(clock, heard, "after {at} ms");
        }
    }

    /// More interruptions than the clock keeps: only the sound between the first ones of them is counted late.
    #[test]
    fn too_many_interruptions_never_make_the_clock_run_ahead() {
        const BITS: usize = 50;
        for (at, (clock, heard)) in listen_to_bits(BITS, |n| 20 - n % 10).into_iter().enumerate() {
            let bit = at / 30;
            if bit == 0 || bit > BITS - 32 {
                assert_eq!(clock, heard, "after {at} ms");
            } else {
                assert!(clock <= heard, "{clock} frames instead of {heard} after {at} ms");
            }
        }
    }
}

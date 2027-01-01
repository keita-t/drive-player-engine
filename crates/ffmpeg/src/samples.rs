//! FFmpeg's sample formats, as the engine's.

use ffmpeg_sys::*;

/// A sample as some decoder gives it.
trait Sample: Copy {
    /// The same on a scale from -1 to 1.
    fn normalize(self) -> f32;
}

impl Sample for u8 {
    fn normalize(self) -> f32 {
        (f32::from(self) - 128.0) / 128.0
    }
}

impl Sample for i16 {
    fn normalize(self) -> f32 {
        f32::from(self) / 32_768.0
    }
}

// FFmpeg aligns samples of fewer bits, such as 24, to the top.
impl Sample for i32 {
    fn normalize(self) -> f32 {
        self as f32 / 2_147_483_648.0
    }
}

impl Sample for i64 {
    fn normalize(self) -> f32 {
        self as f32 / 9_223_372_036_854_775_808.0
    }
}

impl Sample for f32 {
    fn normalize(self) -> f32 {
        self
    }
}

impl Sample for f64 {
    fn normalize(self) -> f32 {
        self as f32
    }
}

/// Appends the samples of `frame` to `out`, interleaved and normalized. `false` if they are in a format that is not
/// plain numbers.
pub(crate) fn append(frame: &AVFrame, out: &mut Vec<f32>) -> bool {
    let (frames, channels) = (frame.nb_samples as usize, frame.ch_layout.nb_channels as usize);
    // SAFETY: a decoded audio frame holds `frames` samples per channel in the format it names: a planar one behind one
    // pointer of `extended_data` per channel, a packed one all behind the first. They are aligned for their type.
    unsafe {
        match frame.format {
            AV_SAMPLE_FMT_U8 => packed::<u8>(frame, frames * channels, out),
            AV_SAMPLE_FMT_S16 => packed::<i16>(frame, frames * channels, out),
            AV_SAMPLE_FMT_S32 => packed::<i32>(frame, frames * channels, out),
            AV_SAMPLE_FMT_S64 => packed::<i64>(frame, frames * channels, out),
            AV_SAMPLE_FMT_FLT => packed::<f32>(frame, frames * channels, out),
            AV_SAMPLE_FMT_DBL => packed::<f64>(frame, frames * channels, out),
            AV_SAMPLE_FMT_U8P => planar::<u8>(frame, frames, channels, out),
            AV_SAMPLE_FMT_S16P => planar::<i16>(frame, frames, channels, out),
            AV_SAMPLE_FMT_S32P => planar::<i32>(frame, frames, channels, out),
            AV_SAMPLE_FMT_S64P => planar::<i64>(frame, frames, channels, out),
            AV_SAMPLE_FMT_FLTP => planar::<f32>(frame, frames, channels, out),
            AV_SAMPLE_FMT_DBLP => planar::<f64>(frame, frames, channels, out),
            _ => return false,
        }
    }
    true
}

/// # Safety
///
/// `frame`'s first plane holds `count` samples of type `S`.
unsafe fn packed<S: Sample>(frame: &AVFrame, count: usize, out: &mut Vec<f32>) {
    // SAFETY: what the caller vouches for.
    let samples = unsafe { std::slice::from_raw_parts((*frame.extended_data).cast::<S>(), count) };
    out.extend(samples.iter().map(|sample| sample.normalize()));
}

/// # Safety
///
/// Each of `frame`'s first `channels` planes holds `frames` samples of type `S`.
unsafe fn planar<S: Sample>(frame: &AVFrame, frames: usize, channels: usize, out: &mut Vec<f32>) {
    let base = out.len();
    out.resize(base + frames * channels, 0.0);
    for channel in 0..channels {
        // SAFETY: what the caller vouches for.
        let samples = unsafe { std::slice::from_raw_parts((*frame.extended_data.add(channel)).cast::<S>(), frames) };
        for (out, sample) in out[base + channel..].iter_mut().step_by(channels).zip(samples) {
            *out = sample.normalize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scale_ends_at_one() {
        assert_eq!([0_u8, 128, 255].map(Sample::normalize), [-1.0, 0.0, 127.0 / 128.0]);
        assert_eq!([i16::MIN, 0, 16_384].map(Sample::normalize), [-1.0, 0.0, 0.5]);
        assert_eq!([i32::MIN, 0, 1 << 30].map(Sample::normalize), [-1.0, 0.0, 0.5]);
        assert_eq!([i64::MIN, 0, 1 << 62].map(Sample::normalize), [-1.0, 0.0, 0.5]);
    }
}

//! The audio of a media as the engine reads it: frames with numbers.

use std::sync::{Arc, Once};

use drive_player_engine::{AudioReader, ByteSource, Length, MediaError, MediaInfo, MediaOpener, PcmBlock, Speaker};
use ffmpeg_sys::*;

use crate::{
    chain::{self, Chain, Part},
    decoder::Decoder,
    input::Input,
    numbering::Numbering,
    samples,
};

/// Opens media with FFmpeg.
///
/// The formats are those the FFmpeg that is linked was built with: `third-party/ffmpeg/components.txt`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FfmpegOpener;

impl MediaOpener for FfmpegOpener {
    fn open(&self, bytes: Arc<dyn ByteSource>, size: u64) -> Result<Box<dyn AudioReader>, MediaError> {
        // A library has no business writing to its host's error stream, which is where FFmpeg comments on every media.
        static QUIET: Once = Once::new();
        // SAFETY: sets one number, which the linked FFmpeg shares with no one.
        QUIET.call_once(|| unsafe { av_log_set_level(AV_LOG_QUIET) });
        let reader = FfmpegReader::open(bytes.clone(), size)?;
        if reader.info.container == "ogg" {
            let parts = chain::parts(&*bytes, size)?;
            if parts.len() > 1 {
                let open = |range| -> Result<Box<dyn AudioReader>, _> {
                    let part = Part { bytes: bytes.clone(), range };
                    let size = part.open()?;
                    Ok(Box::new(FfmpegReader::open(Arc::new(part), size)?))
                };
                return Ok(Box::new(Chain::new(parts.into_iter().map(open).collect::<Result<_, MediaError>>()?)?));
            }
        }
        Ok(Box::new(reader))
    }
}

struct FfmpegReader {
    input: Input,
    decoder: Decoder,
    info: MediaInfo,
    numbering: Numbering,
    /// How many frames before a target decoding has to begin for the target to come out as if all before it had been
    /// decoded.
    preroll: i64,
    /// Decoded, and not handed out yet.
    ahead: Option<PcmBlock>,
}

impl FfmpegReader {
    fn open(bytes: Arc<dyn ByteSource>, size: u64) -> Result<Self, MediaError> {
        let mut input = Input::open(bytes, size)?;
        let mut decoder = Decoder::new(&input)?;

        // What a container says about its audio is not always what comes out of the decoder: HE-AAC often states half the
        // rate. So the first frame decides, which also shows that there is something to play.
        let Some(first) = decoder.next(&mut input)? else {
            return Err(MediaError::Corrupt("there is no sound in it".into()));
        };
        let sample_rate = first.sample_rate as u32;
        let speakers = speakers(&first.ch_layout);
        if sample_rate == 0 || speakers.is_empty() {
            return Err(MediaError::Corrupt("its rate or channels are not known".into()));
        }

        let stream = input.stream();
        let origin = if stream.start_time == AV_NOPTS_VALUE { 0 } else { stream.start_time };
        let mut numbering = Numbering::new(origin, stream.time_base, sample_rate);
        let mut ahead = PcmBlock::default();
        let audible = fill(&mut ahead, first, &mut numbering)?;

        let codec = input.codec();
        // SAFETY: an open stream has codec parameters.
        let parameters = unsafe { &*input.stream().codecpar };
        let info = MediaInfo {
            container: input.container(),
            sample_rate,
            speakers,
            bits_per_sample: u32::try_from(parameters.bits_per_raw_sample).ok().filter(|bits| *bits > 0),
            bit_rate: [parameters.bit_rate, input.format().bit_rate]
                .into_iter()
                .find_map(|rate| u64::try_from(rate).ok().filter(|rate| *rate > 0)),
            length: length(&input, &numbering),
            codec: codec.clone(),
        };
        let preroll = preroll(&codec).max(parameters.seek_preroll.into());
        Ok(Self { input, decoder, info, numbering, preroll, ahead: audible.then_some(ahead) })
    }

    /// Decodes the next frames into `block`; `false` at the end.
    fn decode(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError> {
        while let Some(frame) = self.decoder.next(&mut self.input)? {
            if frame.sample_rate as u32 != self.info.sample_rate
                || frame.ch_layout.nb_channels as usize != self.info.speakers.len()
            {
                return Err(MediaError::Unsupported("its rate or channels change on the way".into()));
            }
            if fill(block, frame, &mut self.numbering)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Goes to `from` and decodes up to `target`, and says where that led: to `target`, or to the end of the media if that
    /// comes first. `None` if it did not come to either, since a demuxer may also end up past the one, or find nothing.
    fn land(&mut self, from: i64, target: u64) -> Result<Option<u64>, MediaError> {
        self.ahead = None;
        self.input.seek(self.numbering.timestamp_of(from))?;
        self.decoder.flush();
        self.numbering.lose_count();

        let channels = self.info.speakers.len();
        let mut block = PcmBlock::default();
        let (mut landed, mut end) = (None, None);
        while self.decode(&mut block)? {
            let landed = *landed.get_or_insert(block.start);
            let block_end = block.start + (block.samples.len() / channels) as u64;
            if block_end <= target {
                end = Some(block_end);
                continue;
            }
            let early = target.saturating_sub(block.start);
            block.samples.drain(..early as usize * channels);
            block.start += early;
            self.ahead = Some(block);
            return Ok((landed <= target).then_some(target));
        }
        let stated = match self.info.length {
            Length::Exact(length) => Some(length).filter(|length| *length <= target),
            _ => None,
        };
        Ok(end.or(stated))
    }
}

impl AudioReader for FfmpegReader {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn seek(&mut self, frame: u64) -> Result<u64, MediaError> {
        let second = i64::from(self.info.sample_rate);
        // The preroll of the first frames is what the encoder put before them.
        let from = frame as i64 - self.preroll;
        // Not every demuxer finds every place: FFmpeg's for FLAC gives up within the last blocks of a file, where it
        // has nothing to compare with. Any earlier place will do as well, and only costs the decoding up to the target.
        let mut outcome = Ok(frame);
        for back in [0, second, 10 * second, frame as i64] {
            match self.land(from - back, frame) {
                Ok(Some(at)) => return Ok(at),
                // Going on from there is better than nothing. What is missing in between is silence.
                Ok(None) => outcome = Ok(frame),
                Err(error @ MediaError::Io(_)) => return Err(error),
                Err(error) => outcome = Err(error),
            }
        }
        outcome
    }

    fn read(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError> {
        match self.ahead.take() {
            Some(ahead) => {
                *block = ahead;
                Ok(true)
            }
            None => self.decode(block),
        }
    }
}

/// Puts what was decoded into `block`, with its number, and says whether any of it is part of the audio.
///
/// Usually the decoder has already cut off an encoder's delay, on the demuxer's word. But some demuxers say so only when
/// a media is opened and not after going back to its beginning, so anything numbered before the first frame is cut here.
fn fill(block: &mut PcmBlock, frame: &AVFrame, numbering: &mut Numbering) -> Result<bool, MediaError> {
    block.samples.clear();
    if !samples::append(frame, &mut block.samples) {
        return Err(MediaError::Unsupported(format!("its samples are in an unknown format ({})", frame.format)));
    }
    let number = numbering.number(frame.pts, frame.nb_samples as u64);
    let before = number.min(0).unsigned_abs() as usize * frame.ch_layout.nb_channels as usize;
    block.samples.drain(..before.min(block.samples.len()));
    block.start = number.max(0) as u64;
    Ok(!block.samples.is_empty())
}

/// How long the audio is, as far as the container knows.
fn length(input: &Input, numbering: &Numbering) -> Length {
    let (stream, format) = (input.stream(), input.format());
    if stream.duration == AV_NOPTS_VALUE || stream.duration < 0 {
        return Length::Unknown;
    }
    let mut frames = numbering.frames_in(stream.duration);
    // For Opus in Ogg, FFmpeg counts the encoder's delay in, unlike for anything else.
    if input.container() == "ogg" && input.codec() == "opus" {
        // SAFETY: an open stream has codec parameters.
        let delay = unsafe { (*stream.codecpar).initial_padding };
        frames = frames.saturating_sub(u64::try_from(delay).unwrap_or(0));
    }
    if format.duration_estimation_method == AVFMT_DURATION_FROM_BITRATE {
        Length::Estimated(frames)
    } else {
        Length::Exact(frames)
    }
}

/// How many frames a decoder of `codec` needs to settle, where that is more than what the container states.
///
/// Transform codecs compute each block from the one before it as well, and some carry more: an MP3 frame may take bits
/// from up to nine frames back, and HE-AAC rebuilds its upper band from the history of the lower one. Opus states the
/// loudness of its bands as differences; the 80 ms its specification asks for leave an error of -50 dB, which halves with
/// every further block.
fn preroll(codec: &str) -> i64 {
    match codec {
        "mp3" => 12 * 1152,
        "aac" => 8 * 2048,
        "vorbis" => 2 * 8192,
        "opus" => 20 * 960,
        _ => 0,
    }
}

/// The speakers of a layout. Some media only say how many channels there are; those are in the usual order for that many.
fn speakers(layout: &AVChannelLayout) -> Vec<Speaker> {
    let mut usual = AVChannelLayout::default();
    let layout = if layout.order == AV_CHANNEL_ORDER_UNSPEC {
        // SAFETY: fills a layout of plain values, which needs no freeing.
        unsafe { av_channel_layout_default(&mut usual, layout.nb_channels) };
        &usual
    } else {
        layout
    };
    (0..layout.nb_channels.max(0) as u32)
        // SAFETY: the layout is valid, and the index within it.
        .map(|index| match unsafe { av_channel_layout_channel_from_index(layout, index) } {
            AV_CHAN_FRONT_LEFT => Speaker::FrontLeft,
            AV_CHAN_FRONT_RIGHT => Speaker::FrontRight,
            AV_CHAN_FRONT_CENTER => Speaker::FrontCenter,
            AV_CHAN_LOW_FREQUENCY => Speaker::LowFrequency,
            AV_CHAN_BACK_LEFT => Speaker::BackLeft,
            AV_CHAN_BACK_RIGHT => Speaker::BackRight,
            AV_CHAN_BACK_CENTER => Speaker::BackCenter,
            AV_CHAN_SIDE_LEFT => Speaker::SideLeft,
            AV_CHAN_SIDE_RIGHT => Speaker::SideRight,
            _ => Speaker::Other,
        })
        .collect()
}

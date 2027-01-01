//! The audio of a media as the engine reads it: frames with numbers.

use std::{
    collections::VecDeque,
    sync::{Arc, Once},
};

use drive_player_engine::{AudioReader, ByteSource, Length, MediaError, MediaInfo, MediaOpener, PcmBlock, Speaker};
use ffmpeg_sys::*;

use crate::{decoder::Decoder, input::Input, numbering::Numbering, samples};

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
        Ok(Box::new(FfmpegReader::open(bytes, size)?))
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
    ahead: VecDeque<PcmBlock>,
    /// What comes after that, with its timestamp, if it had to be decoded to see whether there is more.
    following: Option<(PcmBlock, i64)>,
    /// The number of the frame after all that was decoded, once a timestamp has told.
    end: Option<i64>,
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
        // A stream can begin with a packet that gives no sound yet, and then starts only with the first that does.
        let origin = if stream.start_time == AV_NOPTS_VALUE { 0 } else { stream.start_time.max(first.pts) };
        let numbering = Numbering::new(origin, stream.time_base, sample_rate);
        // Usually the decoder has already cut off an encoder's delay, on the demuxer's word.
        let delay = -numbering.frame_at(first.pts).unwrap_or(0);
        let (mut block, timestamp) = (PcmBlock::default(), first.pts);
        fill(&mut block, first)?;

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
            length: length(&input, &numbering, sample_rate),
            codec: codec.clone(),
        };
        let preroll = preroll(&codec).max(parameters.seek_preroll.into());
        let following = (!block.samples.is_empty()).then_some((block, timestamp));
        let mut reader =
            Self { input, decoder, info, numbering, preroll, ahead: VecDeque::new(), following, end: None };
        if reader.numbering.is_rounded() {
            reader.measure_blocks(-delay)?;
        }
        reader.pass_over(delay)?;
        Ok(reader)
    }

    /// Finds out from the first two blocks, the first of which begins at the frame `first`, where others can begin. An
    /// encoder's delay may have been cut off the first, so that only the second has the size they all have.
    fn measure_blocks(&mut self, first: i64) -> Result<(), MediaError> {
        let mut frames = [0; 2];
        for frames in &mut frames {
            let mut block = PcmBlock::default();
            if self.decode(&mut block)?.is_some() {
                *frames = self.frames(&block);
                self.ahead.push_back(block);
            }
        }
        let (one, step) = match self.info.codec.as_str() {
            // Its blocks are of two sizes, the smaller one of no less than 256 with the usual encoders. What comes out of a
            // block is a quarter of it and a quarter of the one before.
            "vorbis" => (first, 256 / 4),
            // Its blocks are shorter than a millisecond. But decoding can only begin at some, which are eight apart or more.
            "truehd" => (first, 8 * frames[1]),
            _ => (first + frames[0], frames[1]),
        };
        self.numbering.count_in_blocks(one, step);
        Ok(())
    }

    /// How many frames there are in `block`.
    fn frames(&self, block: &PcmBlock) -> i64 {
        (block.samples.len() / self.info.speakers.len()) as i64
    }

    /// Lets the next `count` frames go, and says how many of them there were not.
    fn pass_over(&mut self, mut count: i64) -> Result<i64, MediaError> {
        let mut block = PcmBlock::default();
        while count > 0 && self.read(&mut block)? {
            let frames = self.frames(&block);
            if frames > count {
                block.samples.drain(..count as usize * self.info.speakers.len());
                self.ahead.push_front(std::mem::take(&mut block));
                return Ok(0);
            }
            count -= frames;
        }
        Ok(count.max(0))
    }

    /// Decodes the next frames into `block`, and returns their timestamp; `None` at the end.
    fn decode(&mut self, block: &mut PcmBlock) -> Result<Option<i64>, MediaError> {
        let timestamp = match self.following.take() {
            Some((following, timestamp)) => {
                *block = following;
                timestamp
            }
            None => match self.decode_block(block)? {
                Some(timestamp) => timestamp,
                None => return Ok(None),
            },
        };
        let frames = self.frames(block);
        let end = self.numbering.frame_at(timestamp).or(self.end).map(|first| first + frames);
        self.end = end;
        if let Some(padding) = end.map(|end| self.padding(end - frames, end)).filter(|padding| *padding > 0) {
            let mut following = PcmBlock::default();
            match self.decode_block(&mut following)? {
                // The stated length is wrong, and what is there is heard.
                Some(timestamp) => self.following = Some((following, timestamp)),
                None => block.samples.truncate((frames - padding) as usize * self.info.speakers.len()),
            }
        }
        Ok(Some(timestamp))
    }

    /// How many frames are only there to fill up the block from the frame `first` to before `end`, should it be the last.
    ///
    /// Most containers say that of the block itself, and FFmpeg does what they say. Some have only the length of the whole:
    /// WAV, and MP4 where it was written piece by piece.
    fn padding(&self, first: i64, end: i64) -> i64 {
        match self.info.length {
            Length::Exact(length) if (first + 1..end).contains(&(length as i64)) => end - length as i64,
            _ => 0,
        }
    }

    /// As [`decode`](Self::decode), for the next block as the decoder gives it.
    fn decode_block(&mut self, block: &mut PcmBlock) -> Result<Option<i64>, MediaError> {
        while let Some(frame) = self.decoder.next(&mut self.input)? {
            if frame.sample_rate as u32 != self.info.sample_rate
                || frame.ch_layout.nb_channels as usize != self.info.speakers.len()
            {
                return Err(MediaError::Unsupported("its rate or channels change on the way".into()));
            }
            fill(block, frame)?;
            if !block.samples.is_empty() {
                return Ok(Some(frame.pts));
            }
        }
        Ok(None)
    }

    /// Goes to `from` and decodes up to `target`, and says where that led: to `target`, or to the end of the media if that
    /// comes first. `None` if it did not come to either: a demuxer may also end up past the one, or find nothing, or not
    /// say where it is.
    fn land(&mut self, from: i64, target: u64) -> Result<Option<u64>, MediaError> {
        self.ahead.clear();
        self.following = None;
        self.end = None;
        self.input.seek(self.numbering.timestamp_of(from))?;
        self.decoder.flush(&self.input)?;

        // The first frame with a timestamp says which ones those before it are, so they are kept until then.
        let mut unnumbered = 0;
        let first = loop {
            let mut block = PcmBlock::default();
            let Some(timestamp) = self.decode(&mut block)? else {
                // At the beginning it is known without.
                break (from <= 0 && unnumbered > 0).then_some(0);
            };
            let frames = self.frames(&block);
            self.ahead.push_back(block);
            if let Some(number) = self.numbering.frame_at(timestamp) {
                break Some(number - unnumbered);
            }
            unnumbered += frames;
        };
        match first {
            Some(first) if first <= target as i64 => {
                let missing = self.pass_over(target as i64 - first)?;
                Ok(Some(target - missing as u64))
            }
            None if unnumbered == 0 => Ok(match self.info.length {
                Length::Exact(length) => Some(length).filter(|length| *length <= target),
                _ => None,
            }),
            _ => Ok(None),
        }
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
                // Going on from there is better than nothing.
                Ok(None) => outcome = Ok(frame),
                Err(error @ MediaError::Io(_)) => return Err(error),
                Err(error) => outcome = Err(error),
            }
        }
        outcome
    }

    fn read(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError> {
        match self.ahead.pop_front() {
            Some(ahead) => {
                *block = ahead;
                Ok(true)
            }
            None => Ok(self.decode(block)?.is_some()),
        }
    }
}

/// Puts what was decoded into `block`.
fn fill(block: &mut PcmBlock, frame: &AVFrame) -> Result<(), MediaError> {
    block.samples.clear();
    if !samples::append(frame, &mut block.samples) {
        return Err(MediaError::Unsupported(format!("its samples are in an unknown format ({})", frame.format)));
    }
    Ok(())
}

/// How long the audio is, as far as the container knows.
fn length(input: &Input, numbering: &Numbering, sample_rate: u32) -> Length {
    let (stream, format) = (input.stream(), input.format());
    let is_from_size = format.duration_estimation_method == AVFMT_DURATION_FROM_BITRATE;
    if input.container() == "caf" && is_from_size && stream.nb_frames > 0 {
        // Where all frames have the same size there is no other statement, and the demuxer has counted them.
        return Length::Exact(stream.nb_frames as u64);
    }
    if stream.duration == AV_NOPTS_VALUE || stream.duration < 0 {
        // Matroska states how long all of it is together, and rounds that.
        return match u64::try_from(format.duration) {
            Ok(duration) => Length::Estimated(duration.saturating_mul(u64::from(sample_rate)) / AV_TIME_BASE),
            Err(_) => Length::Unknown,
        };
    }
    let mut frames = numbering.frames_in(stream.duration);
    // For Opus in Ogg, FFmpeg counts the encoder's delay in, unlike for anything else.
    if input.container() == "ogg" && input.codec() == "opus" {
        // SAFETY: an open stream has codec parameters.
        let delay = unsafe { (*stream.codecpar).initial_padding };
        frames = frames.saturating_sub(u64::try_from(delay).unwrap_or(0));
    }
    if is_from_size { Length::Estimated(frames) } else { Length::Exact(frames) }
}

/// How many frames a decoder of `codec` needs to settle, where that is more than what the container states.
///
/// Transform codecs compute each block from the one before it as well, and some carry more: an MP3 frame may take bits
/// from up to nine frames back, and HE-AAC rebuilds its upper band from the history of the lower one. Opus states the
/// loudness of its bands as differences; the 80 ms its specification asks for leave an error of -50 dB, which halves with
/// every further block. AMR is a model of a voice, and takes a second to forget another one.
fn preroll(codec: &str) -> i64 {
    match codec {
        "mp3" => 12 * 1152,
        "mp1" | "mp2" => 2 * 1152,
        "aac" => 8 * 2048,
        "vorbis" => 2 * 8192,
        "opus" => 30 * 960,
        "ac3" | "eac3" => 2 * 1536,
        "dts" => 4 * 4096,
        "amr_nb" => 50 * 160,
        "amr_wb" => 50 * 320,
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

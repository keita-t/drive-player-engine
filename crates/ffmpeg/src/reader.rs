//! The audio of a media as the engine reads it: frames with numbers.

mod gaps;
mod pages;

use std::{
    collections::VecDeque,
    sync::{Arc, Once},
};

use drive_player_engine::{
    AudioReader, ByteSource, Landing, Length, MediaError, MediaInfo, MediaOpener, PcmBlock, Speaker,
};
use ffmpeg_sys::*;

use self::gaps::SILENT_BLOCK;
use crate::{
    chain::Chain,
    decoder::Decoder,
    error::silent,
    input::Input,
    numbering::{Beginning, Numbering, Run},
    samples,
    seeking::seeking,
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
        let input = Input::open(bytes.clone(), size)?;
        if input.is_chained() {
            return Ok(Box::new(Chain::open(bytes, size)?));
        }
        Ok(Box::new(FfmpegReader::new(input)?.ok_or_else(silent)?))
    }
}

pub(crate) struct FfmpegReader {
    input: Input,
    decoder: Decoder,
    info: MediaInfo,
    numbering: Numbering,
    /// How many frames before a target decoding has to begin for the target to come out as if all before it had been
    /// decoded.
    preroll: i64,
    /// Decoded, and not handed out yet.
    ahead: VecDeque<PcmBlock>,
    /// What comes after that, as the decoder gave it, each with its timestamp. What is between two blocks is seen from the later
    /// one.
    following: VecDeque<(PcmBlock, i64)>,
    /// A block whose memory is used again.
    spare: PcmBlock,
    /// How many frames of silence come before the first one of these.
    silence: i64,
    /// How many frames of silence there were since the last seek, and how many of sound from where it led up to its target.
    silent: i64,
    settled: i64,
    /// The number of the first frame that comes out of the decoder. It is negative if that is something an encoder put before the sound.
    beginning: i64,
    /// Where the first page of an Ogg file with sound is, and how many frames later it ends than it says, which can be wrong.
    first_page: Option<(u64, i64)>,
    /// Where the page is on which the last block ended.
    page: Option<u64>,
    /// The frames at which an Ogg file may begin, the most likely one first, until that is known.
    supposed: Vec<i64>,
    /// The number of the first frame of the last page of an Ogg file, if there is a gap before it.
    after_gap: Option<i64>,
    /// The number of the next frame after `ahead`, by counting from where the last seek led, if that is known.
    counted: Option<i64>,
    /// The number of the same frame, by the last timestamp.
    end: Option<i64>,
    /// The number of the frame after the last packet, if the media says how many there are, and how many frames before that are
    /// only there to fill it up.
    last: Option<(i64, i64)>,
    /// How many frames are to be held back, since they are not heard if they are the last ones. FFmpeg cuts those off by their
    /// timestamps, and these are not the right ones in a stretch that an estimate led to.
    held_back: Option<i64>,
}

impl FfmpegReader {
    /// Reads the audio of `input`; `None` if there is no sound in it.
    pub fn new(mut input: Input) -> Result<Option<Self>, MediaError> {
        let mut decoder = Decoder::new(&input)?;

        // What a container says about its audio is not always what comes out of the decoder: HE-AAC often states half the
        // rate. So the first frame decides, which also shows that there is something to play.
        let Some(first) = decoder.next(&mut input)? else { return Ok(None) };
        let sample_rate = first.sample_rate as u32;
        let speakers = speakers(&first.ch_layout);
        if sample_rate == 0 || speakers.is_empty() {
            return Err(MediaError::Corrupt("its rate or channels are not known".into()));
        }

        let stream = input.stream();
        // SAFETY: an open stream has codec parameters.
        let parameters = unsafe { &*stream.codecpar };
        // Where nothing states when a stream starts, it is with the first sound, but what comes before zero is the encoder's.
        let origin = match stream.start_time {
            // That of an Ogg file is found out from its pages.
            _ if input.is_ogg() => 0,
            AV_NOPTS_VALUE if first.pts == AV_NOPTS_VALUE => input.beginning().unwrap_or(0).max(0),
            AV_NOPTS_VALUE => first.pts.max(0),
            start => start,
        };
        let numbering = Numbering::new(origin, stream.time_base, sample_rate);
        // Usually the decoder has already cut off an encoder's delay, on the demuxer's word.
        let delay = match numbering.frame_at(first.pts) {
            _ if input.is_ogg() => parameters.initial_padding.into(),
            first => -first.unwrap_or(0),
        };
        let (mut block, timestamp) = (PcmBlock::default(), first.pts);
        fill(&mut block, first)?;

        let codec = input.codec();
        let info = MediaInfo {
            container: input.container(),
            sample_rate,
            speakers,
            bits_per_sample: u32::try_from(parameters.bits_per_raw_sample).ok().filter(|bits| *bits > 0),
            bit_rate: [parameters.bit_rate, input.format().bit_rate]
                .into_iter()
                .find_map(|rate| u64::try_from(rate).ok().filter(|rate| *rate > 0)),
            length: length(&input, &numbering, sample_rate),
            seeking: seeking(&input),
            codec: codec.clone(),
        };
        let preroll = preroll(&codec).max(parameters.seek_preroll.into());
        let last = input.end_of_packets().and_then(|end| numbering.frame_at(end)).map(|last| match info.length {
            Length::Exact(length) => (last, (last - length as i64).max(0)),
            _ => (last, 0),
        });
        let mut reader = Self {
            input,
            decoder,
            info,
            numbering,
            preroll,
            ahead: VecDeque::new(),
            following: VecDeque::new(),
            spare: PcmBlock::default(),
            silence: 0,
            silent: 0,
            settled: 0,
            beginning: -delay,
            first_page: None,
            page: None,
            supposed: Vec::new(),
            after_gap: None,
            // There can be a gap even before the first sound.
            counted: Some(-delay.max(0)),
            end: Some(-delay.max(0)),
            last,
            held_back: None,
        };
        if !block.samples.is_empty() {
            reader.following.push_back((block, timestamp));
        }
        if reader.input.is_ogg() {
            reader.find_beginning()?;
        }
        if reader.numbering.is_rounded() {
            reader.measure_blocks(-delay)?;
        }
        reader.pass_over(-reader.beginning)?;
        // All that there is can be what an encoder put before and behind the sound.
        let is_over = reader.ahead.is_empty() && reader.following.is_empty();
        if reader.input.is_ogg() && is_over && !(reader.look_further()? && !reader.following.is_empty()) {
            return Ok(None);
        }
        Ok(Some(reader))
    }

    /// Learns from the first blocks, of which the very first begins at the frame `first`, what the timestamps of others mean.
    fn measure_blocks(&mut self, first: i64) -> Result<(), MediaError> {
        // An encoder's delay may have been cut off the first one. It is then shorter, and its timestamp was rounded again.
        let Some((timestamp, frames)) = self.look_ahead()? else { return Ok(()) };
        // Or there is silence before it.
        self.numbering.begin_learning(timestamp, first.min(0) + frames);
        let (mut step, mut run) = (0, Run::default());
        while run.frames < self.numbering.enough()
            && let Some((timestamp, frames)) = self.look_ahead()?
        {
            if self.silent > 0 {
                // The blocks do not follow each other, and say nothing about others.
                break;
            }
            if run.frames == 0 {
                // Those of Vorbis are of two sizes, the smaller one of no less than 256 with the usual encoders. What comes out
                // of a block is a quarter of it and a quarter of the one before.
                step = if self.info.codec == "vorbis" { 256 / 4 } else { frames };
            } else if self.numbering.learn(&run, step) {
                // This only after another block has followed: the last one of all is shorter, and no measure for others.
                break;
            }
            self.numbering.append(&mut run, timestamp, frames);
        }
        Ok(())
    }

    /// Decodes the next block to hand it out later, and returns its timestamp and how many frames there are in it.
    fn look_ahead(&mut self) -> Result<Option<(i64, i64)>, MediaError> {
        let mut block = PcmBlock::default();
        let Some(timestamp) = self.decode(&mut block)? else { return Ok(None) };
        let frames = self.frames(&block);
        self.ahead.push_back(block);
        Ok(Some((timestamp, frames)))
    }

    /// How many frames there are in `block`.
    fn frames(&self, block: &PcmBlock) -> i64 {
        (block.samples.len() / self.info.speakers.len()) as i64
    }

    /// Lets the next `count` frames go, and says how many of them there were not.
    fn pass_over(&mut self, mut count: i64) -> Result<i64, MediaError> {
        let mut block = PcmBlock::default();
        while count > 0 {
            if self.ahead.is_empty() && self.silence > 0 {
                count -= self.fall_silent(count);
                continue;
            }
            if !self.read(&mut block)? {
                break;
            }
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
        if self.silence == 0 {
            if self.following.is_empty() && !self.look_further()? {
                return Ok(None);
            }
            self.silence = self.silence_before_next()?;
        }
        if self.silence > 0 {
            let frames = self.fall_silent(SILENT_BLOCK);
            block.samples.clear();
            block.samples.resize(frames as usize * self.info.speakers.len(), 0.0);
            return Ok(Some(AV_NOPTS_VALUE));
        }

        let Some((mut next, timestamp)) = self.following.pop_front() else { return Ok(None) };
        std::mem::swap(block, &mut next);
        self.spare = next;
        let frames = self.frames(block);
        let end = self.numbering.frame_at(timestamp).or(self.end).map(|first| first + frames);
        self.end = end;
        self.counted = self.counted.map(|first| first + frames);
        if self.held_back.is_none()
            && let Some(padding) = end.map(|end| self.padding(end - frames, end)).filter(|padding| *padding > 0)
            // If there is more, the stated length is wrong, and what is there is heard.
            && self.following.is_empty()
            && !self.look_further()?
        {
            block.samples.truncate((frames - padding) as usize * self.info.speakers.len());
        }
        Ok(Some(timestamp))
    }

    /// Decodes at least another block to see what follows, and says whether there is one.
    fn look_further(&mut self) -> Result<bool, MediaError> {
        let mut block = std::mem::take(&mut self.spare);
        let Some(timestamp) = self.decode_block(&mut block)? else { return Ok(false) };
        self.following.push_back((block, timestamp));
        if self.input.is_ogg() {
            self.date_newest()?;
        }
        Ok(true)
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

    /// Decodes so much that the frames to be held back come after the next block. At the end it drops those, and takes note of where
    /// the estimate that led here should have been.
    fn look_past_held_back(&mut self) -> Result<(), MediaError> {
        while let Some(held_back) = self.held_back
            && (self.ahead.is_empty()
                || self.ahead.iter().skip(1).map(|block| self.frames(block)).sum::<i64>() < held_back)
        {
            if self.look_ahead()?.is_some() {
                continue;
            }
            self.held_back = None;
            let mut surplus = held_back as usize * self.info.speakers.len();
            while let Some(block) = self.ahead.back_mut().filter(|_| surplus > 0) {
                let dropped = surplus.min(block.samples.len());
                block.samples.truncate(block.samples.len() - dropped);
                surplus -= dropped;
                if block.samples.is_empty() {
                    self.ahead.pop_back();
                }
            }
            if let (Some(end), Some((last, _))) = (self.end, self.last) {
                self.input.note_error(self.numbering.timestamp_of(last) - self.numbering.timestamp_of(end));
            }
        }
        Ok(())
    }

    /// Goes to `from` and decodes up to `target`, and says where that led: to `target`, or to the end of the media if that
    /// comes first. `None` if it did not come to either: a demuxer may also end up past the one, or find nothing, or not
    /// say where it is.
    fn land(&mut self, from: i64, target: u64, way: Way) -> Result<Option<Landing>, MediaError> {
        self.ahead.clear();
        self.following.clear();
        (self.silence, self.silent, self.page) = (0, 0, None);
        // As when the media was opened: what begins later than it should has a gap before it.
        let beginning = if self.input.is_ogg() { self.beginning } else { 0 };
        (self.counted, self.end) = if from <= 0 { (Some(beginning), Some(beginning)) } else { (None, None) };
        let timestamp = match self.input.beginning() {
            Some(beginning) if from <= 0 && self.input.is_ogg() => beginning,
            _ => self.numbering.timestamp_of(from),
        };
        let is_estimated = match way {
            Way::Seek => self.input.seek(timestamp).map(|()| false)?,
            Way::SeekNear => self.input.seek_near(timestamp)?,
            Way::Resume => self.input.resume(timestamp).map(|()| self.input.is_within_estimate())?,
        };
        // Some of what the answer rests on is only seen now.
        self.info.seeking = seeking(&self.input);
        self.held_back = self.last.filter(|_| self.input.is_within_estimate()).map(|(_, padding)| padding);
        self.decoder.flush(&self.input)?;

        // Until the timestamps have told which frames these are, all of them are kept.
        let mut run = Run::default();
        let first = loop {
            let Some((timestamp, frames)) = self.look_ahead()? else {
                // At the beginning it is known without them, unless they are only too few to tell.
                break (from <= 0 && run.frames > 0 && !self.numbering.is_rounded()).then_some(0);
            };
            if from <= 0
                && run.frames == 0
                && let Some(first) = self.numbering.beginning_of_first(timestamp, frames)
            {
                break Some(first);
            }
            self.numbering.append(&mut run, timestamp, frames);
            match self.numbering.beginning(&run) {
                Beginning::At(first) => break Some(first),
                Beginning::Unclear => {}
                Beginning::Unknown => break None,
            }
        };
        self.counted = first.map(|first| first + self.ahead.iter().map(|block| self.frames(block)).sum::<i64>());
        let frame = match first {
            Some(first) if first <= target as i64 => {
                let missing = self.pass_over(target as i64 - first)?;
                self.settled = target as i64 - first - self.silent;
                // An estimate can lead so close to the end of a short media that it seems to end before it begins.
                Some(target.saturating_sub(missing as u64))
            }
            None if run.frames == 0 => match self.info.length {
                Length::Exact(length) => Some(length).filter(|length| *length <= target),
                _ => None,
            },
            _ => None,
        };
        Ok(frame.map(|frame| Landing { frame, is_estimated }))
    }
}

/// How a target is meant.
#[derive(Clone, Copy)]
enum Way {
    Seek,
    SeekNear,
    /// By the number it had when it was read.
    Resume,
}

impl FfmpegReader {
    /// How many more frames of sound the decoder needed to settle after it was sent to `from`.
    ///
    /// Silence on the way does not help it. And where there is a gap, a demuxer may have gone to behind it.
    fn missing(&self, from: i64) -> i64 {
        let missing = self.preroll - self.settled;
        if from > 0 && missing > 0 && (self.silent > 0 || self.is_gap(missing)) { missing } else { 0 }
    }

    /// Goes to `frame`, which is meant in that `way`, and returns where that led.
    fn go(&mut self, frame: u64, way: Way) -> Result<u64, MediaError> {
        let second = i64::from(self.info.sample_rate);
        // The preroll of the first frames is what the encoder put before them.
        let from = frame as i64 - self.preroll;
        // Not every demuxer finds every place: FFmpeg's for FLAC gives up within the last blocks of a file, where it
        // has nothing to compare with. Any earlier place will do as well, and only costs the decoding up to the target.
        let mut outcome = Ok(frame);
        let mut earlier = VecDeque::from([0, second, 10 * second, frame as i64]);
        while let Some(back) = earlier.pop_front() {
            match self.land(from - back, frame, way) {
                Ok(Some(landing)) => match self.missing(from - back) {
                    0 => return Ok(landing.frame),
                    missing => earlier.push_front((back + missing).max(2 * back).max(self.silent)),
                },
                // Going on from there is better than nothing.
                Ok(None) => outcome = Ok(frame),
                Err(error @ MediaError::Io(_)) => return Err(error),
                Err(error) => outcome = Err(error),
            }
        }
        outcome
    }
}

impl AudioReader for FfmpegReader {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn seek(&mut self, frame: u64) -> Result<u64, MediaError> {
        self.go(frame, Way::Seek)
    }

    fn resume(&mut self, frame: u64) -> Result<u64, MediaError> {
        self.go(frame, Way::Resume)
    }

    fn seek_near(&mut self, frame: u64) -> Result<Landing, MediaError> {
        let from = frame as i64 - self.preroll;
        match self.land(from, frame, Way::SeekNear) {
            Ok(Some(landing)) if landing.is_estimated || self.missing(from) == 0 => Ok(landing),
            Err(error @ MediaError::Io(_)) => Err(error),
            // What is there is not what was expected. Everything else is tried to get to the right place.
            _ => Ok(Landing { frame: self.seek(frame)?, is_estimated: false }),
        }
    }

    fn read(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError> {
        self.look_past_held_back()?;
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
    if input.is_matroska() || stream.duration < 0 {
        // Matroska only states how long the longest stream is, and FFmpeg takes that for the length of each.
        return input
            .seconds(numbering.start())
            .map_or(Length::Unknown, |seconds| Length::Estimated((seconds * f64::from(sample_rate)).round() as u64));
    }
    let mut frames = numbering.frames_in(stream.duration);
    // For Opus in Ogg, FFmpeg counts the encoder's delay in, unlike for anything else.
    if input.is_ogg() && input.codec() == "opus" {
        // SAFETY: an open stream has codec parameters.
        let delay = unsafe { (*stream.codecpar).initial_padding };
        frames = frames.saturating_sub(u64::try_from(delay).unwrap_or(0));
    }
    if is_from_size || numbering.is_rounded() { Length::Estimated(frames) } else { Length::Exact(frames) }
}

/// How many frames a decoder of `codec` needs to settle, where that is more than what the container states.
///
/// Transform codecs compute each block from the one before it as well, and some carry more: an MP3 frame may take bits
/// from up to nine frames back, and HE-AAC rebuilds its upper band from the history of the lower one. Opus states the
/// loudness of its bands as differences; the 80 ms its specification asks for leave an error of -50 dB, which halves with
/// every further block. AMR repeats what it has heard, and a steady tone for seconds. Its wideband makes up the highest sounds
/// from random numbers: those are others after every seek, and as loud.
fn preroll(codec: &str) -> i64 {
    match codec {
        "mp3" => 12 * 1152,
        "mp1" | "mp2" => 2 * 1152,
        "aac" => 8 * 2048,
        "vorbis" => 2 * 8192,
        "opus" => 30 * 960,
        "ac3" | "eac3" => 2 * 1536,
        "dts" => 4 * 4096,
        "amr_nb" => 500 * 160,
        "amr_wb" => 500 * 320,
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

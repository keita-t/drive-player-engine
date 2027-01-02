//! Decoding an audio stream's packets.

use std::{ptr, slice};

use drive_player_engine::MediaError;
use ffmpeg_sys::*;

use crate::{
    error::{check, message},
    input::Input,
};

/// How many packets in a row may be undecodable before the media is given up. A damaged stretch is skipped; a
/// media with nothing else in it is not worth reading through.
const MAX_DAMAGED_PACKETS: u32 = 200;

/// FFmpeg's decoder for one stream.
pub(crate) struct Decoder {
    context: *mut AVCodecContext,
    packet: *mut AVPacket,
    frame: *mut AVFrame,
    /// Whether its settings are others than `Input` has, since another recording followed.
    is_changed: bool,
    /// Undecodable packets since the last frame.
    damaged: u32,
}

// SAFETY: as for `Input`.
unsafe impl Send for Decoder {}

impl Decoder {
    /// A decoder for the audio of `input`.
    pub fn new(input: &Input) -> Result<Self, MediaError> {
        // SAFETY: each of these is checked before it is used.
        let (packet, frame) = unsafe { (av_packet_alloc(), av_frame_alloc()) };
        let mut decoder = Self { context: ptr::null_mut(), packet, frame, is_changed: false, damaged: 0 };
        if packet.is_null() || frame.is_null() {
            return Err(out_of_memory());
        }
        decoder.open(input, None)?;
        Ok(decoder)
    }

    /// Begins anew, with other `settings` than those that `input` has for its codec, if there are any.
    fn open(&mut self, input: &Input, settings: Option<&[u8]>) -> Result<(), MediaError> {
        let stream = input.stream();
        // SAFETY: the stream is open and describes its codec. What is allocated here is checked before it is used, and
        // owned by `self` from the start.
        unsafe {
            let codec = avcodec_find_decoder((*stream.codecpar).codec_id);
            if codec.is_null() {
                return Err(MediaError::Unsupported(format!("there is no decoder for {}", input.codec())));
            }
            avcodec_free_context(&mut self.context);
            self.context = avcodec_alloc_context3(codec);
            if self.context.is_null() {
                return Err(out_of_memory());
            }
            let corrupt = |code| MediaError::Corrupt(message(code));
            check(avcodec_parameters_to_context(self.context, stream.codecpar)).map_err(corrupt)?;
            if let Some(settings) = settings {
                av_free((*self.context).extradata.cast());
                // FFmpeg may read a little further than to the end.
                (*self.context).extradata = av_malloc(settings.len() + AV_INPUT_BUFFER_PADDING_SIZE as usize).cast();
                (*self.context).extradata_size = 0;
                if (*self.context).extradata.is_null() {
                    return Err(out_of_memory());
                }
                let extradata = (*self.context).extradata;
                ptr::copy_nonoverlapping(settings.as_ptr(), extradata, settings.len());
                ptr::write_bytes(extradata.add(settings.len()), 0, AV_INPUT_BUFFER_PADDING_SIZE as usize);
                (*self.context).extradata_size = settings.len() as _;
            }
            // The decoder cuts an encoder's delay and padding off, and moves the timestamps by as much. It has to know
            // their unit for that.
            (*self.context).pkt_timebase = stream.time_base;
            // Where AC-3 leaves something out the decoder puts in noise. This makes it the same noise whenever it is the same
            // sound, and not another one after every seek. No other decoder has this option, and then nothing happens.
            av_opt_set(self.context.cast(), c"cons_noisegen".as_ptr(), c"1".as_ptr(), AV_OPT_SEARCH_CHILDREN);
            check(avcodec_open2(self.context, codec, ptr::null_mut())).map_err(corrupt)?;
            self.is_changed = settings.is_some();
            Ok(())
        }
    }

    /// Decodes the next frame, or finds the end.
    pub fn next(&mut self, input: &mut Input) -> Result<Option<&AVFrame>, MediaError> {
        loop {
            // SAFETY: the decoder is open, and the frame is its own.
            match unsafe { avcodec_receive_frame(self.context, self.frame) } {
                0 => {
                    self.damaged = 0;
                    // SAFETY: the frame was just filled, and stays so until the next call.
                    return Ok(Some(unsafe { &*self.frame }));
                }
                AVERROR_EOF => return Ok(None),
                code if code == averror(libc::EAGAIN) => self.feed(input)?,
                code => self.forgive(code)?,
            }
        }
    }

    /// Gives the decoder its next packet, or tells it that there is none.
    fn feed(&mut self, input: &mut Input) -> Result<(), MediaError> {
        let more = input.read(self.packet)?;
        // Another recording can follow in the same file, which was encoded with other settings. FFmpeg's decoder for Vorbis does not
        // notice, and would make noise of it. And what it has of the one before does not belong to that.
        if more && let Some(settings) = self.new_settings() {
            self.open(input, Some(&settings))?;
        }
        // SAFETY: the decoder is open; the packet was just filled, or the null one says that the stream ends.
        let code = unsafe {
            let code = avcodec_send_packet(self.context, if more { self.packet } else { ptr::null() });
            av_packet_unref(self.packet);
            code
        };
        check(code).map(|_| ()).or_else(|code| self.forgive(code))
    }

    /// What comes with the packet if its codec has other settings from there on.
    fn new_settings(&self) -> Option<Vec<u8>> {
        // SAFETY: the packet was just filled, and has as many of these as it says, each with its data.
        unsafe {
            let (data, count) = ((*self.packet).side_data, (*self.packet).side_data_elems);
            (0..count as usize)
                .map(|index| &*data.add(index))
                .find(|data| data.type_ == AV_PKT_DATA_NEW_EXTRADATA)
                .map(|settings| slice::from_raw_parts(settings.data, settings.size).to_vec())
        }
    }

    /// Passes over data that cannot be decoded, as long as there is hope.
    fn forgive(&mut self, code: i32) -> Result<(), MediaError> {
        self.damaged += 1;
        if self.damaged > MAX_DAMAGED_PACKETS { Err(MediaError::Corrupt(message(code))) } else { Ok(()) }
    }

    /// Forgets everything decoded so far, for a stream that goes on elsewhere.
    pub fn flush(&mut self, input: &Input) -> Result<(), MediaError> {
        if self.is_changed || input.codec().starts_with("amr_") {
            // FFmpeg's decoders for AMR do not listen to the other call, and would go on with the voice from before.
            self.open(input, None)?;
        } else {
            // SAFETY: the decoder is open.
            unsafe { avcodec_flush_buffers(self.context) };
        }
        self.damaged = 0;
        Ok(())
    }
}

fn out_of_memory() -> MediaError {
    std::io::Error::from(std::io::ErrorKind::OutOfMemory).into()
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: `self` owns these, and FFmpeg frees null pointers as nothing.
        unsafe {
            av_frame_free(&mut self.frame);
            av_packet_free(&mut self.packet);
            avcodec_free_context(&mut self.context);
        }
    }
}

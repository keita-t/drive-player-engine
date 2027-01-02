//! Decoding an audio stream's packets.

use std::ptr;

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
    /// Undecodable packets since the last frame.
    damaged: u32,
}

// SAFETY: as for `Input`.
unsafe impl Send for Decoder {}

impl Decoder {
    /// A decoder for the audio of `input`.
    pub fn new(input: &Input) -> Result<Self, MediaError> {
        let stream = input.stream();
        // SAFETY: the stream is open and describes its codec. What is allocated here is checked before it is used, and
        // owned by `decoder` from the start.
        unsafe {
            let codec = avcodec_find_decoder((*stream.codecpar).codec_id);
            if codec.is_null() {
                return Err(MediaError::Unsupported(format!("there is no decoder for {}", input.codec())));
            }
            let decoder = Self {
                context: avcodec_alloc_context3(codec),
                packet: av_packet_alloc(),
                frame: av_frame_alloc(),
                damaged: 0,
            };
            if decoder.context.is_null() || decoder.packet.is_null() || decoder.frame.is_null() {
                return Err(std::io::Error::from(std::io::ErrorKind::OutOfMemory).into());
            }
            let corrupt = |code| MediaError::Corrupt(message(code));
            check(avcodec_parameters_to_context(decoder.context, stream.codecpar)).map_err(corrupt)?;
            // The decoder cuts an encoder's delay and padding off, and moves the timestamps by as much. It has to know
            // their unit for that.
            (*decoder.context).pkt_timebase = stream.time_base;
            if input.is_ogg() && input.codec() == "opus" {
                // There the delay is counted as sound. The decoder knows it from the header of the codec, of which this is its own copy, and
                // would cut it off once: when it is new, but not when it goes back to the beginning.
                let (header, size) = ((*decoder.context).extradata, (*decoder.context).extradata_size);
                if size >= 12 {
                    header.add(10).write_bytes(0, 2);
                }
            }
            // Where AC-3 leaves something out the decoder puts in noise. This makes it the same noise whenever it is the same
            // sound, and not another one after every seek. No other decoder has this option, and then nothing happens.
            av_opt_set(decoder.context.cast(), c"cons_noisegen".as_ptr(), c"1".as_ptr(), AV_OPT_SEARCH_CHILDREN);
            check(avcodec_open2(decoder.context, codec, ptr::null_mut())).map_err(corrupt)?;
            Ok(decoder)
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
        // SAFETY: the decoder is open; the packet was just filled, or the null one says that the stream ends.
        let code = unsafe {
            let code = avcodec_send_packet(self.context, if more { self.packet } else { ptr::null() });
            av_packet_unref(self.packet);
            code
        };
        check(code).map(|_| ()).or_else(|code| self.forgive(code))
    }

    /// Passes over data that cannot be decoded, as long as there is hope.
    fn forgive(&mut self, code: i32) -> Result<(), MediaError> {
        self.damaged += 1;
        if self.damaged > MAX_DAMAGED_PACKETS { Err(MediaError::Corrupt(message(code))) } else { Ok(()) }
    }

    /// Forgets everything decoded so far, for a stream that goes on elsewhere.
    pub fn flush(&mut self, input: &Input) -> Result<(), MediaError> {
        if input.codec().starts_with("amr_") {
            // FFmpeg's decoders for AMR do not listen to that, and would go on with the voice from before.
            *self = Self::new(input)?;
        } else {
            self.damaged = 0;
            // SAFETY: the decoder is open.
            unsafe { avcodec_flush_buffers(self.context) };
        }
        Ok(())
    }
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

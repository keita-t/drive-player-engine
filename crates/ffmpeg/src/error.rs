//! FFmpeg's error codes, and what else is said of a media that cannot be played.

use std::ffi::{CStr, c_char, c_int};

use drive_player_engine::MediaError;

/// Splits a return value into a result and an error code.
pub(crate) fn check(code: c_int) -> Result<c_int, c_int> {
    if code < 0 { Err(code) } else { Ok(code) }
}

/// What FFmpeg says an error code means.
pub(crate) fn message(code: c_int) -> String {
    let mut text = [0 as c_char; 128];
    // SAFETY: the buffer has the size stated, and FFmpeg ends what it writes with a zero.
    unsafe {
        ffmpeg_sys::av_strerror(code, text.as_mut_ptr(), text.len());
        CStr::from_ptr(text.as_ptr()).to_string_lossy().into_owned()
    }
}

/// Nothing can be heard of a media, as it has no frame of sound, or none but those that an encoder put before and behind it.
pub(crate) fn silent() -> MediaError {
    MediaError::Corrupt("there is no sound in it".into())
}

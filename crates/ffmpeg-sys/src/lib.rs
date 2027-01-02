//! FFmpeg's C interface, as far as the engine uses it.
//!
//! `bindings.rs` is written by `generate.sh` from the headers of the release in `third-party/ffmpeg`. Here is only what
//! the headers define in ways that cannot be translated by themselves.

#[allow(missing_docs, non_camel_case_types, non_snake_case, non_upper_case_globals)]
#[allow(clippy::all, clippy::undocumented_unsafe_blocks)]
mod bindings;

pub use bindings::*;

use std::os::raw::c_int;

/// The timestamp of something that has none.
pub const AV_NOPTS_VALUE: i64 = i64::MIN;

/// How many units of time a second has where a format context states one for the media as a whole.
pub const AV_TIME_BASE: f64 = 1_000_000.0;

/// To [`av_log_set_level`]: nothing is written anywhere.
pub const AV_LOG_QUIET: c_int = -8;

/// To [`avio_alloc_context`]'s `seek`: asks for the size instead of seeking.
pub const AVSEEK_SIZE: c_int = 0x10000;
/// For a format context: give only the timestamps the container states.
pub const AVFMT_FLAG_NOFILLIN: c_int = 0x0010;

/// Among the flags of an input format: where its packets are is only learned by reading them.
pub const AVFMT_GENERIC_INDEX: c_int = 0x0100;

/// To [`avformat_index_get_entry_from_timestamp`]: the last place that is not after the timestamp.
pub const AVSEEK_FLAG_BACKWARD: c_int = 1;
/// To [`av_add_index_entry`]: decoding can begin there.
pub const AVINDEX_KEYFRAME: c_int = 1;

/// Among the dispositions of a stream: it is one picture, such as a cover.
pub const AV_DISPOSITION_ATTACHED_PIC: c_int = 1 << 10;

/// To [`av_opt_set`]: the option may be one of the codec's own.
pub const AV_OPT_SEARCH_CHILDREN: c_int = 1;

/// To [`av_dict_get`]: the key may go on, as with the language of a tag.
pub const AV_DICT_IGNORE_SUFFIX: c_int = 2;

/// An error code made of four characters.
const fn error_tag(tag: [u8; 4]) -> c_int {
    -i32::from_le_bytes(tag)
}

/// The end of the file, or of what a decoder has to give.
pub const AVERROR_EOF: c_int = error_tag(*b"EOF ");
/// The data is not what its format says it is.
pub const AVERROR_INVALIDDATA: c_int = error_tag(*b"INDA");
/// FFmpeg found itself doing something its authors did not foresee.
pub const AVERROR_BUG: c_int = error_tag(*b"BUG!");

/// The code for a system error number.
pub const fn averror(errno: c_int) -> c_int {
    -errno
}

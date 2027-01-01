//! Decodes media for [`drive_player_engine`] with FFmpeg.
//!
//! [`FfmpegOpener`] is all there is to it. What it can open is decided where FFmpeg is built, in
//! `third-party/ffmpeg/components.txt`, and not here: nothing in this crate depends on a format, but for how long a few
//! codecs need to settle after a seek.
//!
//! FFmpeg is linked as shared libraries under the LGPL 2.1 or later.

mod chain;
mod decoder;
mod error;
mod input;
mod numbering;
mod reader;
mod samples;

pub use reader::FfmpegOpener;

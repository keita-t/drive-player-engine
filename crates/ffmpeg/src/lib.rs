//! Decodes media for [`drive_player_engine`] with FFmpeg.
//!
//! [`FfmpegOpener`] is all there is to it. What it can open is decided where FFmpeg is built, in
//! `third-party/ffmpeg/components.txt`, and not here. This crate names a format only where FFmpeg leaves something open that
//! exact positions need, such as how long a codec takes to settle after a seek, or where it would read more than it has to.
//!
//! FFmpeg is linked as shared libraries under the LGPL 2.1 or later.

mod chain;
mod contents;
mod decoder;
mod error;
mod input;
mod matroska;
mod numbering;
mod ogg;
mod reader;
mod samples;
mod seeking;
mod steady;

pub use reader::FfmpegOpener;

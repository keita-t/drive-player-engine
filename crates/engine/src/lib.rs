//! # A playback engine that keeps time
//!
//! [`Engine`] plays audio media one after the other, without a gap between them, and knows at every moment which frame
//! of which item is being heard. It is meant to be built into players on any platform, and so it contains neither a
//! decoder nor a way to a loudspeaker: those are handed to it.
//!
//! | what the engine needs | port | who implements it |
//! |---|---|---|
//! | the bytes of a media | [`ByteOrigin`], [`ByteSource`] | the host; [`LocalFile`] for files |
//! | their audio | [`MediaOpener`], [`AudioReader`] | a decoding library: `drive-player-engine-ffmpeg` |
//! | something that plays sound | [`AudioOutput`], [`AudioStream`] | the platform |
//!
//! ## One tape
//!
//! Everything that is played is written onto one *tape*: a run of frames in the output's rate and channels that has no
//! gaps and no end. The output reads it, and the number of the frame that is being heard is the engine's only clock.
//!
//! ```text
//!             recorder writes here ─┐
//!  ───────────────┬─────────────────┴──
//!      item A     │   item B                       one frame after the other, numbered
//!  ────────┬──────┴────────────────────
//!          └─ heard now
//! ```
//!
//! An item that follows another begins on the frame after the other's last one, and there is nothing in between that
//! could be a gap. A position is a distance on the tape, an item is over when the frame it ends on has been heard, and a
//! seek cuts the tape and goes on behind the cut. No timer, no decoder's timestamp and no callback order has a say in
//! any of it.

mod clock;
mod convert;
mod engine;
mod file;
mod media;
mod mix;
mod output;
mod recorder;
mod resample;
mod session;
#[cfg(test)]
mod studio;
mod tape;
mod time;

pub use engine::{Config, Engine};
pub use file::LocalFile;
pub use media::{
    Aim, AudioReader, ByteOrigin, ByteSource, Item, Landing, Length, MediaError, MediaInfo, MediaOpener, PcmBlock,
    Seeking, Speaker,
};
pub use output::{AudioOutput, AudioStream, OutputAlarm, OutputError, SoundSource, StreamSpec};
pub use session::{Event, NotCurrent, Phase, PlaybackError, PlayingId, Snapshot};

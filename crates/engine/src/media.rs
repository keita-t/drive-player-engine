//! What the engine needs from whoever supplies and decodes the media: the ports toward bytes and decoders.

use std::{fmt, io, sync::Arc, time::Duration};

/// **The bytes of one media file, read by position.**
///
/// A source is made for one playing of an item ([`ByteOrigin::source`]), and everything about it that may take long
/// happens in [`open`](Self::open) and [`read_at`](Self::read_at), on threads of the engine that wait for nothing else.
/// So a source may block for as long as its bytes need, and there is nothing to prepare ahead of time.
///
/// An `Err` is a failure and never the end: the engine stops at the sound it has and reports the playing as failed. The
/// end of the file is where [`open`](Self::open) said it is.
pub trait ByteSource: Send + Sync {
    /// Connects to the bytes and says how many there are. Called once, before the first read.
    fn open(&self) -> io::Result<u64>;

    /// Reads into `buffer` from `position` on, and says how many bytes that was: at least one, unless `position` is at
    /// the end. Called by one thread at a time.
    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize>;

    /// Makes the call that is waiting, and every later one, fail at once.
    ///
    /// Called from another thread than the one that reads, when the playing is not wanted any more. A source that can
    /// wait on a network has to answer it: until the read returns, the item that replaces this one cannot be heard. One
    /// that reads from a local file has nothing to do.
    fn cancel(&self) {}
}

/// **Where the bytes of an item come from**: makes a [`ByteSource`] for each playing of it.
pub trait ByteOrigin: Send + Sync {
    /// A new source for the item's bytes. It is not to connect to anything yet ([`ByteSource::open`] does).
    fn source(&self) -> Arc<dyn ByteSource>;
}

/// How close to its target a seek has to lead.
///
/// It makes a difference only for a media that has nothing to look the target up in ([`Seeking::ReadThrough`]), and there only if it
/// can at least be estimated where that is. Any other seek is exact.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Aim {
    /// To the very frame, whatever has to be read for that.
    #[default]
    Exact,
    /// To about the target, if everything before it would have to be read otherwise. The sound is the media's as ever. What is only
    /// about right is which moment of it that is said to be ([`Snapshot::is_estimated`](crate::Snapshot::is_estimated)).
    Near,
}

/// One thing to play, and where to begin.
#[derive(Clone)]
pub struct Item {
    /// Where its bytes come from.
    pub origin: Arc<dyn ByteOrigin>,
    /// The position its first sound is taken from. One that lies past the end starts it from its head.
    pub start: Duration,
    /// How close to that it has to begin.
    pub aim: Aim,
}

impl Item {
    /// The item whose bytes come from `origin`, from its head.
    pub fn new(origin: impl ByteOrigin + 'static) -> Self {
        Self { origin: Arc::new(origin), start: Duration::ZERO, aim: Aim::Exact }
    }

    /// The same item, from `start` on.
    pub fn starting_at(self, start: Duration) -> Self {
        Self { start, aim: Aim::Exact, ..self }
    }

    /// The same item, from about `start` on, if the exact place could only be found by reading everything before it.
    pub fn starting_near(self, start: Duration) -> Self {
        Self { start, aim: Aim::Near, ..self }
    }
}

impl fmt::Debug for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Item").field("start", &self.start).field("aim", &self.aim).finish_non_exhaustive()
    }
}

/// The speaker a channel is meant for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Speaker {
    FrontLeft,
    FrontRight,
    FrontCenter,
    LowFrequency,
    BackLeft,
    BackRight,
    BackCenter,
    SideLeft,
    SideRight,
    /// A position the engine has no place for. The channel is not heard.
    Other,
}

/// How long the audio of a media is, in frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Length {
    /// Stated by the media, or counted.
    Exact(u64),
    /// Rounded by the media, or derived from the size and the bit rate. The latter can be off by seconds.
    Estimated(u64),
    /// Not known before it has been played through.
    Unknown,
}

impl Length {
    /// The number of frames, however well it is known.
    pub fn frames(self) -> Option<u64> {
        match self {
            Self::Exact(frames) | Self::Estimated(frames) => Some(frames),
            Self::Unknown => None,
        }
    }
}

/// What has to be read for a seek to a place that is far from everything read before.
///
/// So this is about how long a seek can take where the bytes come from afar, and lets a host show that it is waiting, or
/// fetch them ahead of time. It is not about where a seek leads: that is the right frame in all media that are made as usual,
/// whatever the answer is ([`AudioReader::seek`]), unless a host asks for less ([`Aim::Near`]).
///
/// It can be relied on for media as they are usually made. Where one is broken or so unusual that nobody can tell without
/// reading it, the answer is [`ReadThrough`](Self::ReadThrough): then a seek takes no longer than is expected, but maybe less.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seeking {
    /// Only what is close to the target, which is no more than about half a minute of the media before it. Where that is can
    /// be looked up or calculated. For the latter, a few other places are read the first time, to see that it is right.
    Direct,
    /// Short stretches from all over the media, one after the other, until the target is found between them. Together they
    /// are a small part of a long media, but each is a read of its own.
    Search,
    /// Everything up to the target. What was read once does not have to be read again: after that, a seek is direct. Only what was
    /// read hours before may count as not read, and several recordings that follow each other in one file are read from the
    /// beginning every time.
    ///
    /// Nothing in such a media tells exactly where a moment is. Where the bytes are at hand that hardly matters, as they are read in
    /// no time. Where they come from afar, what a host is advised to do depends on whether it can be estimated.
    ReadThrough {
        /// By how much the position can be wrong at most after a seek that need only lead [near](Aim::Near) its target. Such a seek
        /// reads little, and a host can tell by this whether that is good enough for what it does.
        ///
        /// `None` if there is nothing to estimate from, and every seek is exact and reads everything. Then a host is advised not
        /// to offer seeks to what was not read yet, or to show that they take long. They are not refused.
        estimate: Option<Duration>,
    },
}

/// What a media turned out to be once it was opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaInfo {
    /// The container, by the name the decoding library has for it.
    pub container: String,
    /// The codec of the audio that is played, by the name the decoding library has for it.
    pub codec: String,
    /// Frames per second, as they come out of the decoder.
    pub sample_rate: u32,
    /// The channels of a frame, in order.
    pub speakers: Vec<Speaker>,
    /// The size of a sample as it was coded, where that means anything: a lossy codec has none.
    pub bits_per_sample: Option<u32>,
    /// Bits per second, where the media states it or it follows from the size.
    pub bit_rate: Option<u64>,
    /// How long the audio is.
    pub length: Length,
    /// What a seek has to read. This is a property of the one media, and not of its format: some files of a format have an
    /// index, and others have none.
    ///
    /// It is what the opening has shown. Should a seek show that it is otherwise, this changes
    /// ([`Snapshot::info`](crate::Snapshot::info)).
    pub seeking: Seeking,
}

/// Decoded audio: interleaved samples, nominally from -1 to 1, in the rate and channels of [`MediaInfo`].
#[derive(Clone, Debug, Default)]
pub struct PcmBlock {
    /// The samples, frame by frame.
    pub samples: Vec<f32>,
}

/// Where an [`AudioReader`] has gone to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Landing {
    /// The number of the next frame, or of the frames there are if the media ends before the target.
    pub frame: u64,
    /// Whether that number is only about right.
    pub is_estimated: bool,
}

/// **The audio of one opened media, as one run of frames.**
///
/// Frame 0 is the first frame that was there before encoding, and the last one is the last that was: what an encoder
/// adds in front or behind (delay, padding) is not part of the audio, and a reader never lets it through. That, and that a
/// seek leads to the right frame, is all that gapless playback asks of a decoder.
///
/// What to make of a damaged media is the reader's own affair. It gives what it can read, one frame after the other, and
/// does not have to account for what is missing.
pub trait AudioReader: Send {
    /// What the media is, for all that is known by now. Of this only [`seeking`](MediaInfo::seeking) may change after a seek.
    fn info(&self) -> &MediaInfo;

    /// Makes the next block begin exactly at `frame`, and returns that. If the media ends before it there is no next block,
    /// and what is returned is the number of its frames: that may be the first time anyone learns it.
    ///
    /// Where that frame is may be concluded from what the media says, and from how such media are made. A reader sees whether that
    /// holds as far as it can without reading everything before a target that is far away, which would make every seek slow where
    /// the bytes come from afar. So in exceptional media it can be another frame, and nobody knows. In all others it is not.
    ///
    /// The frames are to be the same as if everything before had been decoded: whatever a decoder needs to settle
    /// happens here and is not heard.
    fn seek(&mut self, frame: u64) -> Result<u64, MediaError>;

    /// As [`seek`](Self::seek), but if that had to read everything before `frame`, it may lead to some other frame close to it, and
    /// say that it is `frame`.
    ///
    /// Frames are counted on from there, as if it were right, until something is sought again. What a reader learns in the meantime
    /// about how far off that is, it may use for the next seek, and not before.
    fn seek_near(&mut self, frame: u64) -> Result<Landing, MediaError> {
        Ok(Landing { frame: self.seek(frame)?, is_estimated: false })
    }

    /// Goes back to a frame that was read since the last seek, or to the next one, by the number it had then. Returns that, or the
    /// number of frames up to the end if that comes before it.
    ///
    /// This is how playback goes on when the output has to begin anew, with nothing skipped or heard twice. A reader whose numbers
    /// can be estimates has to tell it from a seek: to that the same number may mean another frame by now.
    fn resume(&mut self, frame: u64) -> Result<u64, MediaError> {
        self.seek(frame)
    }

    /// Replaces `block` by the next frames, one or more of them, and says so with `true`; `false` at the end.
    fn read(&mut self, block: &mut PcmBlock) -> Result<bool, MediaError>;
}

/// **Opens media**: finds out what some bytes are and prepares to decode their audio.
///
/// The engine is written against this and knows no format itself. An opener that hands each media to one of several
/// others is how different decoding libraries would work side by side.
pub trait MediaOpener: Send + Sync {
    /// Opens the media in `bytes`, which are `size` bytes and already [open](ByteSource::open), ready to read from its
    /// first frame. Called on a thread of the engine's that does nothing else.
    fn open(&self, bytes: Arc<dyn ByteSource>, size: u64) -> Result<Box<dyn AudioReader>, MediaError>;
}

/// Why a media cannot be played, or not any further.
#[derive(Debug)]
pub enum MediaError {
    /// Its bytes could not be read.
    Io(io::Error),
    /// It is not in a format that is played, or has no audio.
    Unsupported(String),
    /// Its bytes are not what its format says they are.
    Corrupt(String),
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "the bytes could not be read: {error}"),
            Self::Unsupported(what) => write!(f, "not playable: {what}"),
            Self::Corrupt(what) => write!(f, "damaged: {what}"),
        }
    }
}

impl std::error::Error for MediaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Unsupported(_) | Self::Corrupt(_) => None,
        }
    }
}

impl From<io::Error> for MediaError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

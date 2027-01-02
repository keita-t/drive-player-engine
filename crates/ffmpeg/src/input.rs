//! Reading a media's packets from a [`ByteSource`].

use std::{
    ffi::{CStr, c_int, c_void},
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr, slice,
    sync::Arc,
};

use drive_player_engine::{ByteSource, MediaError};
use ffmpeg_sys::*;

use crate::error::{check, message};

/// How much is read at once. Every read may be a call into the host's language or a request to a server, and a
/// compressed second of music is some tens of kilobytes.
const READ_SIZE: c_int = 64 * 1024;

/// How the list at the beginning of a Matroska file says that what it tells the place of is the index, and how it says that of
/// tags.
const IS_INDEX: [u8; 7] = [0x53, 0xab, 0x84, 0x1c, 0x53, 0xbb, 0x6b];
const IS_TAGS: [u8; 7] = [0x53, 0xab, 0x84, 0x12, 0x54, 0xc3, 0x67];

/// The bytes as FFmpeg reads them: a cursor over a [`ByteSource`].
///
/// To FFmpeg a read that fails and the end of a file are the same: a demuxer that runs into either gives the packets it
/// has and then reports the end. So the failure is kept here, and whoever is told of an end asks whether it was one.
struct Cursor {
    bytes: Arc<dyn ByteSource>,
    size: u64,
    position: u64,
    failure: Option<io::Error>,
    /// While the media is being opened: its first bytes, as far as they were read in one go, up to [`READ_SIZE`]. FFmpeg comes
    /// back to them when it has looked at something else in between.
    head: Option<Vec<u8>>,
}

impl Cursor {
    fn read(&mut self, buffer: &mut [u8]) -> c_int {
        let left = self.size.saturating_sub(self.position);
        if left == 0 {
            return AVERROR_EOF;
        }
        let wanted = buffer.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let buffer = &mut buffer[..wanted];
        let read = match &mut self.head {
            None => read_some(&*self.bytes, self.position, buffer),
            Some(head) => read_opening(&*self.bytes, self.position, buffer, head),
        };
        match read {
            Ok(read) => {
                self.position += read as u64;
                read as c_int
            }
            Err(error) => {
                self.failure = Some(error);
                averror(libc::EIO)
            }
        }
    }

    fn seek(&mut self, offset: i64, whence: c_int) -> i64 {
        if whence & AVSEEK_SIZE != 0 {
            return self.size as i64;
        }
        let base = match whence {
            libc::SEEK_SET => 0,
            libc::SEEK_CUR => self.position,
            libc::SEEK_END => self.size,
            _ => return averror(libc::EINVAL).into(),
        };
        match base.checked_add_signed(offset) {
            Some(position) => {
                self.position = position;
                position as i64
            }
            None => averror(libc::EINVAL).into(),
        }
    }
}

fn read_some(bytes: &dyn ByteSource, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
    match bytes.read_at(position, buffer) {
        Ok(0) => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the bytes end before their stated size")),
        read => read,
    }
}

/// Reads as [`read_some`] while the media is being opened, of which `head` is what its beginning is known to be.
///
/// To find a place in a Matroska file FFmpeg needs the index, and it reads that only when it is first asked for a place. Until
/// then nobody can tell whether there is one that helps. Everything else that the file lists it reads at once. So the index is
/// given out as tags, of which there can be any number: what it really is FFmpeg then sees for itself.
fn read_opening(bytes: &dyn ByteSource, position: u64, buffer: &mut [u8], head: &mut Vec<u8>) -> io::Result<usize> {
    let known = usize::try_from(position).ok().and_then(|position| head.get(position..)).unwrap_or_default();
    if !known.is_empty() {
        let count = known.len().min(buffer.len());
        buffer[..count].copy_from_slice(&known[..count]);
        return Ok(count);
    }
    let mut read = 0;
    // What is cut off in the middle would not be recognized.
    while read == 0
        || read < buffer.len() && (1..IS_INDEX.len()).any(|some| buffer[..read].ends_with(&IS_INDEX[..some]))
    {
        read += read_some(bytes, position + read as u64, &mut buffer[read..])?;
    }
    let buffer = &mut buffer[..read];
    while let Some(at) = buffer.windows(IS_INDEX.len()).position(|bytes| bytes == IS_INDEX) {
        buffer[at..][..IS_TAGS.len()].copy_from_slice(&IS_TAGS);
    }
    if head.len() as u64 == position {
        head.extend_from_slice(&buffer[..read.min(READ_SIZE as usize - head.len())]);
    }
    Ok(read)
}

/// # Safety
///
/// Called by FFmpeg with the cursor an [`Input`] gave it and a buffer of `size` bytes.
unsafe extern "C" fn read(cursor: *mut c_void, buffer: *mut u8, size: c_int) -> c_int {
    // A panic must not unwind into C.
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `Input` keeps the cursor alive for as long as FFmpeg can call this, and uses it only between calls.
        let (cursor, buffer) =
            unsafe { (&mut *cursor.cast::<Cursor>(), slice::from_raw_parts_mut(buffer, size as usize)) };
        cursor.read(buffer)
    }))
    .unwrap_or(AVERROR_BUG)
}

/// # Safety
///
/// As for [`read`].
unsafe extern "C" fn seek(cursor: *mut c_void, offset: i64, whence: c_int) -> i64 {
    // SAFETY: as in `read`.
    let cursor = unsafe { &mut *cursor.cast::<Cursor>() };
    cursor.seek(offset, whence)
}

/// A media opened by FFmpeg, and the audio stream of it that is played.
pub(crate) struct Input {
    context: *mut AVFormatContext,
    io: *mut AVIOContext,
    /// Owned; FFmpeg has a copy of this pointer.
    cursor: *mut Cursor,
    stream: usize,
    /// The timestamp of the stream's first packet, once it was read.
    beginning: Option<i64>,
}

// SAFETY: FFmpeg's contexts may be used from any thread, by one at a time, which owning them ensures.
unsafe impl Send for Input {}

impl Input {
    pub fn open(bytes: Arc<dyn ByteSource>, size: u64) -> Result<Self, MediaError> {
        Self::open_with(bytes, size, |_| ())
    }

    /// Opens a small file as if it were a large one: of that only the beginning is read, and a seek leaves out all it does not
    /// need.
    #[cfg(test)]
    pub fn open_as_large(bytes: Arc<dyn ByteSource>, size: u64) -> Result<Self, MediaError> {
        let input = Self::open_with(bytes, size, |context| context.probesize = 32)?;
        // SAFETY: the context is open, and FFmpeg uses it only during the calls to it.
        unsafe { (*input.io).direct = 1 };
        Ok(input)
    }

    fn open_with(
        bytes: Arc<dyn ByteSource>,
        size: u64,
        configure: impl FnOnce(&mut AVFormatContext),
    ) -> Result<Self, MediaError> {
        let cursor =
            Box::into_raw(Box::new(Cursor { bytes, size, position: 0, failure: None, head: Some(Vec::new()) }));
        // SAFETY: each pointer is FFmpeg's own, checked before it is used, and freed by `drop` whatever happens next:
        // `input` owns them from the start.
        unsafe {
            let buffer = av_malloc(READ_SIZE as usize).cast::<u8>();
            let io = avio_alloc_context(buffer, READ_SIZE, 0, cursor.cast(), Some(read), None, Some(seek));
            let mut input = Self { context: ptr::null_mut(), io, cursor, stream: 0, beginning: None };
            let context = avformat_alloc_context();
            if buffer.is_null() || io.is_null() || context.is_null() {
                avformat_free_context(context);
                return Err(io::Error::from(io::ErrorKind::OutOfMemory).into());
            }
            (*context).pb = io;
            configure(&mut *context);
            input.context = context;
            // On failure this frees the context and clears the pointer.
            let opened = avformat_open_input(&mut input.context, ptr::null(), ptr::null(), ptr::null_mut());
            check(opened).map_err(|code| input.failure_or(|| MediaError::Unsupported(message(code))))?;
            if input.is_matroska() {
                // Several packets can share one timestamp there. FFmpeg would fill in those of the others, and add up what it
                // rounds off.
                (*input.context).flags |= AVFMT_FLAG_NOFILLIN;
            }
            let described = avformat_find_stream_info(input.context, ptr::null_mut());
            check(described).map_err(|code| input.failure_or(|| MediaError::Corrupt(message(code))))?;
            // A file that was cut off in transit is no smaller file.
            if let Some(failure) = input.take_failure() {
                return Err(failure);
            }
            input.select_audio()?;
            (*input.cursor).head = None;
            Ok(input)
        }
    }

    /// Chooses the stream to play and has the demuxer leave out all others.
    fn select_audio(&mut self) -> Result<(), MediaError> {
        // SAFETY: the context is open, and `streams` holds `nb_streams` valid pointers.
        unsafe {
            let stream = av_find_best_stream(self.context, AVMEDIA_TYPE_AUDIO, -1, -1, ptr::null_mut(), 0);
            self.stream =
                usize::try_from(stream).map_err(|_| MediaError::Unsupported("there is no audio in it".into()))?;
            for index in 0..(*self.context).nb_streams as usize {
                if index != self.stream {
                    (**(*self.context).streams.add(index)).discard = AVDISCARD_ALL;
                }
            }
        }
        Ok(())
    }

    pub fn format(&self) -> &AVFormatContext {
        // SAFETY: open for as long as `self` is.
        unsafe { &*self.context }
    }

    pub fn stream(&self) -> &AVStream {
        // SAFETY: `select_audio` chose one of the context's streams.
        unsafe { &**self.format().streams.add(self.stream) }
    }

    /// The container's name.
    pub fn container(&self) -> String {
        // SAFETY: an open context has an input format, and its name is a static string.
        unsafe { CStr::from_ptr((*self.format().iformat).name) }.to_string_lossy().into_owned()
    }

    /// Whether the demuxer learns where the packets are only by reading them, unless it has a way of its own.
    pub fn has_generic_index(&self) -> bool {
        // SAFETY: as in `container`.
        unsafe { (*self.format().iformat).flags & AVFMT_GENERIC_INDEX != 0 }
    }

    pub fn is_matroska(&self) -> bool {
        self.container().starts_with("matroska")
    }

    /// The name of the audio's codec.
    pub fn codec(&self) -> String {
        // SAFETY: a stream describes its codec, and the name is a static string for any value.
        unsafe { CStr::from_ptr(avcodec_get_name((*self.stream().codecpar).codec_id)) }.to_string_lossy().into_owned()
    }

    /// The timestamp of the stream's first packet, if it was read and has one.
    pub fn beginning(&self) -> Option<i64> {
        self.beginning.filter(|timestamp| *timestamp != AV_NOPTS_VALUE)
    }

    /// The streams that go on for some time, which a cover or another attachment does not, each with its index.
    pub fn streams(&self) -> impl Iterator<Item = (usize, &AVStream)> {
        let format = self.format();
        // SAFETY: as in `select_audio`.
        let streams = (0..format.nb_streams as usize).map(|index| (index, unsafe { &**format.streams.add(index) }));
        streams.filter(|(_, stream)| {
            kind(stream) != AVMEDIA_TYPE_ATTACHMENT && stream.disposition & AV_DISPOSITION_ATTACHED_PIC == 0
        })
    }

    /// The times, in seconds, of the places in the stream that FFmpeg knows by now, in order.
    pub fn places(&self) -> Vec<f64> {
        let unit = self.stream().time_base;
        // SAFETY: `select_audio` chose one of the context's streams, and an entry is there until something else is done with that.
        unsafe {
            let stream = *self.format().streams.add(self.stream);
            let entries = 0..avformat_index_get_entries_count(stream);
            let times = entries.map(|index| (*avformat_index_get_entry(stream, index)).timestamp as f64);
            times.map(|time| time * f64::from(unit.num) / f64::from(unit.den)).collect()
        }
    }

    /// How many seconds the audio has, where the container only says how long all of it is together. It begins `start` seconds
    /// into the media.
    pub fn seconds(&self, start: f64) -> Option<f64> {
        let (format, stream) = (self.format(), self.stream());
        // SAFETY: both dictionaries belong to the context, which is open.
        let tag = |key| unsafe { tag(stream.metadata, key) };
        let stated = if self.streams().count() == 1 {
            u64::try_from(format.duration).ok()? as f64 / AV_TIME_BASE
        } else {
            // The usual programs add a tag to every stream.
            parse_time(tag(c"DURATION")?)?
        };
        // FFmpeg states the time at which a stream ends, and mkvmerge, which also lists the tags it has added, how long it is.
        // For most streams that is the same, as they begin with the media.
        // SAFETY: as above.
        let is_by_ffmpeg =
            unsafe { self::tag(format.metadata, c"encoder") }.is_some_and(|name| name.starts_with("Lavf"));
        let is_by_mkvmerge = tag(c"_STATISTICS_TAGS").is_some();
        match (is_by_ffmpeg, is_by_mkvmerge) {
            _ if start < 0.1 => Some(stated),
            (true, false) => Some(stated - start).filter(|length| *length >= 0.0),
            (false, true) => Some(stated),
            _ => None,
        }
    }

    /// Reads the next packet of the audio stream into `packet`, which holds none; `false` at the end.
    pub fn read(&mut self, packet: *mut AVPacket) -> Result<bool, MediaError> {
        loop {
            // SAFETY: the context is open, and `packet` is the caller's own.
            let code = unsafe { av_read_frame(self.context, packet) };
            // Before anything else: after a failed read neither an end nor a packet is what it seems.
            if let Some(failure) = self.take_failure() {
                // SAFETY: `packet` is valid, and empty if nothing was read.
                unsafe { av_packet_unref(packet) };
                return Err(failure);
            }
            match code {
                AVERROR_EOF => return Ok(false),
                0.. => {
                    // SAFETY: the packet was just read.
                    let (stream, timestamp) = unsafe { ((*packet).stream_index as usize, (*packet).pts) };
                    if stream == self.stream {
                        self.beginning.get_or_insert(timestamp);
                        return Ok(true);
                    }
                    // SAFETY: as above.
                    unsafe { av_packet_unref(packet) };
                }
                code => return Err(MediaError::Corrupt(message(code))),
            }
        }
    }

    /// Moves to the last place the audio can be decoded from at or before `timestamp`.
    pub fn seek(&mut self, timestamp: i64) -> Result<(), MediaError> {
        // There is nothing before the first packet, and some demuxers refuse to look for it.
        let beginning = self.beginning.unwrap_or(i64::MIN);
        let timestamp = timestamp.max(beginning);
        // FFmpeg's demuxer for CAF goes back to the first frame that is heard, and not to the encoder's delay before it, without
        // which that frame does not come out right. The one for Matroska goes there, but has the delay cut off only once.
        if self.container() == "caf" && timestamp < 0 || self.is_matroska() && timestamp == beginning {
            // SAFETY: the cursor lives as long as `self`, and FFmpeg uses it only during the calls to it.
            let (bytes, size) = unsafe { ((*self.cursor).bytes.clone(), (*self.cursor).size) };
            *self = Self::open(bytes, size)?;
            return Ok(());
        }
        if self.container() == "ogg" {
            // Only some packets of a page state their time. FFmpeg fills in the others, and after a seek it may begin with the
            // time of one and the bytes of another.
            // SAFETY: the context is open, and this only changes what it does to packets from now on.
            unsafe { (*self.context).flags |= AVFMT_FLAG_NOFILLIN };
        }
        // SAFETY: the context is open, and the stream is one of its own.
        let code = unsafe { avformat_seek_file(self.context, self.stream as c_int, i64::MIN, timestamp, timestamp, 0) };
        check(code)
            .map_err(|code| self.failure_or(|| MediaError::Corrupt(format!("cannot seek: {}", message(code)))))?;
        self.take_failure().map_or(Ok(()), Err)
    }

    /// The failure of the bytes, if they failed since this was last asked.
    fn take_failure(&mut self) -> Option<MediaError> {
        // SAFETY: the cursor lives as long as `self`, and FFmpeg uses it only during the calls above.
        unsafe { (*self.cursor).failure.take() }.map(MediaError::Io)
    }

    fn failure_or(&mut self, otherwise: impl FnOnce() -> MediaError) -> MediaError {
        self.take_failure().unwrap_or_else(otherwise)
    }
}

/// What is in a stream.
fn kind(stream: &AVStream) -> AVMediaType {
    // SAFETY: as in `codec`.
    unsafe { (*stream.codecpar).codec_type }
}

/// The value of a tag, of which the key may go on with a language.
///
/// # Safety
///
/// `tags` has to be valid, or null, for as long as the value is used.
unsafe fn tag<'a>(tags: *const AVDictionary, key: &CStr) -> Option<&'a str> {
    // SAFETY: entries and their values, which are strings, live as long as the dictionary.
    unsafe {
        let entry = av_dict_get(tags, key.as_ptr(), ptr::null(), AV_DICT_IGNORE_SUFFIX).as_ref()?;
        CStr::from_ptr(entry.value).to_str().ok()
    }
}

/// The seconds in a time of hours, minutes, and seconds, which may have a fraction.
fn parse_time(time: &str) -> Option<f64> {
    let parts = time.split(':').map(|part| part.parse().ok().filter(|part| *part >= 0.0));
    parts.collect::<Option<Vec<f64>>>()?.into_iter().reduce(|larger, smaller| larger * 60.0 + smaller)
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: `self` owns these. Closing the context leaves an I/O context that was given to it alone; its buffer may
        // have been replaced since it was allocated, so it is the context's current one that is freed.
        unsafe {
            avformat_close_input(&mut self.context);
            if !self.io.is_null() {
                av_free((*self.io).buffer.cast());
                avio_context_free(&mut self.io);
            }
            drop(Box::from_raw(self.cursor));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes of which a read gives so many at most.
    struct Slow(Vec<u8>, usize);

    impl ByteSource for Slow {
        fn open(&self) -> io::Result<u64> {
            Ok(self.0.len() as u64)
        }

        fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
            let count = buffer.len().min(self.1).min(self.0.len() - position as usize);
            buffer[..count].copy_from_slice(&self.0[position as usize..][..count]);
            Ok(count)
        }
    }

    #[test]
    fn the_index_is_given_out_as_tags_however_slowly_it_is_read() {
        // What only begins like it stays as it is, and so does the index itself, which has the same ID.
        let around = [&[1, 2, 0x53][..], &[3, 0x53, 0xab, 0x84, 0x12], &IS_INDEX[3..], &[4; 9]].concat();
        let bytes = [&around[..], &IS_INDEX, &around, &IS_INDEX].concat();
        let expected = [&around[..], &IS_TAGS, &around, &IS_TAGS].concat();
        for most in 1..=bytes.len() {
            let source = Slow(bytes.clone(), most);
            let (mut head, mut read) = (Vec::new(), Vec::new());
            while read.len() < bytes.len() {
                let mut buffer = vec![0; bytes.len() - read.len()];
                let count = read_opening(&source, read.len() as u64, &mut buffer, &mut head).unwrap();
                read.extend_from_slice(&buffer[..count]);
            }
            assert_eq!((&read, &head), (&expected, &expected), "{most} at once");
        }
    }

    #[test]
    fn only_the_beginning_is_kept() {
        let bytes: Vec<u8> = (0..200).collect();
        let mut head = Vec::new();
        for position in [0, 100, 10, 20, 0, 120, 30] {
            let mut buffer = [0; 10];
            let count = read_opening(&Slow(bytes.clone(), 10), position, &mut buffer, &mut head).unwrap();
            assert_eq!(buffer[..count], bytes[position as usize..][..count]);
        }
        assert_eq!(head, bytes[..40]);
    }
}

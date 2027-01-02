//! Reading a media's packets from a [`ByteSource`].

use std::{
    collections::VecDeque,
    ffi::{CStr, c_int, c_void},
    io,
    ops::Range,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr, slice,
    sync::Arc,
    time::Duration,
};

use drive_player_engine::{ByteSource, MediaError};
use ffmpeg_sys::*;

use crate::{
    contents::{Contents, ENOUGH_FOR_A_PACKET, LONGEST_TAG, find_packet},
    error::{check, message},
    matroska,
    ogg::{self, Page},
    steady::Steady,
};

/// How much is read at once. Every read may be a call into the host's language or a request to a server, and a
/// compressed second of music is some tens of kilobytes.
const READ_SIZE: c_int = 64 * 1024;

/// The timestamp of the first packet of an Ogg file, which is before all others whatever the pages say. FFmpeg would find it by what its
/// page says, which can be wrong.
const BEGINNING: i64 = i64::MIN / 2;

/// By then the list at the beginning of a Matroska file has ended. Most have about a hundred bytes.
const LIST_END: usize = 4 * 1024;

/// How many seconds a cluster of a Matroska file can last: the times in it are numbers of milliseconds of 16 bits. An index that
/// has all clusters has no longer gaps.
const LONGEST_CLUSTER: f64 = 33.0;

/// How far apart FFmpeg's timestamps are of stretches of the media that do not go on from each other, as far as is known. No media
/// is that long.
const APART: i64 = 1 << 44;

/// How many stretches of [`READ_SIZE`] are kept of what is read to open a media.
const KEPT: usize = 8;

/// How much is kept at most of what was read since a page of an Ogg file. There are seconds of pictures between two of them with sound.
const LATEST: usize = 32 * READ_SIZE as usize;

/// The bytes as FFmpeg reads them: a cursor over a [`ByteSource`].
///
/// To FFmpeg a read that fails and the end of a file are the same: a demuxer that runs into either gives the packets it
/// has and then reports the end. So the failure is kept here, and whoever is told of an end asks whether it was one.
struct Cursor {
    bytes: Arc<dyn ByteSource>,
    size: u64,
    position: u64,
    failure: Option<io::Error>,
    opening: Opening,
    /// Only for an Ogg file, or as long as it is not known to be none.
    latest: Option<Latest>,
}

impl Cursor {
    fn read(&mut self, buffer: &mut [u8]) -> c_int {
        let left = self.size.saturating_sub(self.position);
        if left == 0 {
            return AVERROR_EOF;
        }
        let wanted = buffer.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let buffer = &mut buffer[..wanted];
        if let Some(latest) = &mut self.latest
            && latest.from(self.position).is_none()
        {
            // It is read from somewhere else on. What was read to open the media may go up to there.
            let (position, bytes) = self.opening.before(self.position, LATEST as u64);
            *latest = Latest { position, bytes };
        }
        let read = self.opening.read(&*self.bytes, self.position, buffer);
        match read {
            Ok(read) => {
                if let Some(latest) = &mut self.latest {
                    latest.add(self.position, &buffer[..read]);
                }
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

/// What was read to open a media: where each stretch begins, and its bytes. FFmpeg and [`Steady`] come back to them when they have
/// looked at something else in between. Most media are opened with no more than this, and of others the first and the last stretches
/// are kept.
#[derive(Default)]
struct Opening {
    stretches: Vec<(u64, Vec<u8>)>,
    /// From then on nothing is added, and all is given up as soon as something else is needed.
    is_over: bool,
}

impl Opening {
    fn read(&mut self, bytes: &dyn ByteSource, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let kept = self.stretches.iter().find_map(|(start, stretch)| {
            let from = usize::try_from(position.checked_sub(*start)?).ok()?;
            stretch.get(from..).filter(|rest| !rest.is_empty())
        });
        if let Some(kept) = kept {
            let count = kept.len().min(buffer.len());
            buffer[..count].copy_from_slice(&kept[..count]);
            return Ok(count);
        }
        if self.is_over {
            self.stretches = Vec::new();
            return read_some(bytes, position, buffer);
        }
        let read = if position == 0 { read_beginning(bytes, buffer)? } else { read_some(bytes, position, buffer)? };
        self.keep(position, &buffer[..read]);
        Ok(read)
    }

    /// Up to `most` of the bytes right before `position`, as far as they were kept, and where they begin.
    fn before(&self, position: u64, most: u64) -> (u64, Vec<u8>) {
        let (mut from, mut bytes) = (position, Vec::new());
        while let Some((start, stretch)) = self
            .stretches
            .iter()
            .find(|(start, stretch)| position - from < most && *start < from && from <= start + stretch.len() as u64)
        {
            let begin = position.saturating_sub(most).max(*start);
            bytes.splice(..0, stretch[(begin - start) as usize..(from - start) as usize].iter().copied());
            from = begin;
        }
        (from, bytes)
    }

    fn keep(&mut self, position: u64, read: &[u8]) {
        match self.stretches.last_mut() {
            Some((start, stretch))
                if *start + stretch.len() as u64 == position && stretch.len() + read.len() <= READ_SIZE as usize =>
            {
                stretch.extend_from_slice(read);
            }
            // A picture, for example, is read as a whole, and only once.
            _ if read.len() > READ_SIZE as usize => {}
            _ => self.stretches.push((position, read.to_vec())),
        }
        if self.stretches.len() > KEPT {
            self.stretches.remove(1);
        }
    }
}

/// What was read last, as far as it is in one piece. Of a page of an Ogg file FFmpeg only gives the packets. Its own buffer may no longer
/// have the beginning of a page that it has just read, and would read all of it again for that.
#[derive(Default)]
struct Latest {
    position: u64,
    bytes: Vec<u8>,
}

impl Latest {
    /// Adds what was `read` from a `position` that it goes up to or beyond.
    fn add(&mut self, position: u64, read: &[u8]) {
        self.bytes.truncate((position - self.position) as usize);
        self.bytes.extend_from_slice(read);
        self.drop_before(self.position + self.bytes.len().saturating_sub(LATEST) as u64);
    }

    fn drop_before(&mut self, position: u64) {
        let before = position.saturating_sub(self.position).min(self.bytes.len() as u64);
        self.bytes.drain(..before as usize);
        self.position += before;
    }

    /// All of it from `position` on, if it has that.
    fn from(&self, position: u64) -> Option<&[u8]> {
        self.bytes.get(usize::try_from(position.checked_sub(self.position)?).ok()?..)
    }
}

/// Reads the first bytes of a media.
///
/// To find a place in a Matroska file FFmpeg needs the index, and it reads that only when it is first asked for a place. Until
/// then nobody can tell whether there is one that helps. Everything else that the file lists it reads at once. So the index is
/// called tags there, of which there can be any number: what it really is FFmpeg then sees for itself. All other bytes are given
/// out as they are.
fn read_beginning(bytes: &dyn ByteSource, buffer: &mut [u8]) -> io::Result<usize> {
    let mut read = read_some(bytes, 0, buffer)?;
    let may_be_matroska = |begin: &[u8]| begin.iter().zip(&matroska::HEADER).all(|(byte, expected)| byte == expected);
    while read < LIST_END.min(buffer.len()) && may_be_matroska(&buffer[..read]) {
        read += read_some(bytes, read as u64, &mut buffer[read..])?;
    }
    matroska::call_index_tags(&mut buffer[..read]);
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

/// A stretch of the media that begins where an estimate led, and goes on as far as was read from there.
///
/// FFmpeg remembers the places of all packets that it reads, by their timestamps. Here these are not the right ones, and must not
/// mix with those that are. So to FFmpeg this is a part of the media that comes long after everything else.
#[derive(Clone, Copy)]
struct Estimate {
    /// Where it begins, and the timestamp that FFmpeg has for that.
    place: i64,
    beginning: i64,
    /// How much later that is than the time the packets are said to have.
    offset: i64,
    /// How much later the packets should be said to be, once that is known. What was said stays as it is until the next seek.
    error: Option<i64>,
}

/// A packet that is read before it is asked for.
struct Packet(*mut AVPacket);

impl Packet {
    fn new() -> Result<Self, MediaError> {
        // SAFETY: this has no requirements.
        let packet = unsafe { av_packet_alloc() };
        if packet.is_null() { Err(io::Error::from(io::ErrorKind::OutOfMemory).into()) } else { Ok(Self(packet)) }
    }
}

impl Drop for Packet {
    fn drop(&mut self) {
        // SAFETY: `self` owns it.
        unsafe { av_packet_free(&mut self.0) };
    }
}

/// A media opened by FFmpeg, and the audio stream of it that is played.
pub(crate) struct Input {
    context: *mut AVFormatContext,
    io: *mut AVIOContext,
    /// Owned; FFmpeg has a copy of this pointer.
    cursor: *mut Cursor,
    stream: usize,
    /// Whether it is an Ogg file with several recordings.
    is_chained: bool,
    /// The page of an Ogg file on which the last packet that was read ended, how many more will end there, and those of them that were
    /// read but not given out.
    page: Option<Page>,
    left: usize,
    ahead: VecDeque<Packet>,
    /// Where the first packet of an Ogg file begins.
    first_place: i64,
    /// The timestamp of the stream's first packet, once it was read.
    beginning: Option<i64>,
    /// How that packet begins, and how long it is.
    first: [u8; 4],
    duration: i64,
    /// Places all over the audio of a Matroska file, once there are any: those that the file lists, or if it does not, those of what
    /// was read when that was all of it. FFmpeg has them as well, and whenever it knows too many it gives up every other one.
    index: Vec<AVIndexEntry>,
    /// Tells where the packets are, if that can be calculated.
    steady: Option<Steady>,
    /// Tells about where they are, if it cannot.
    contents: Option<Contents>,
    /// The last stretch that was reached by that, whether it is being read, and how many there were before it.
    estimate: Option<Estimate>,
    is_within_estimate: bool,
    estimates: i64,
    /// How many bytes may be read to get to a place, rather than calculating where it is, which takes some reads as well.
    near: u64,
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
        let mut input = Self::open_with(bytes, size, |context| context.probesize = 2 * 1024)?;
        input.near = 0;
        // SAFETY: the context is open, and FFmpeg uses it only during the calls to it.
        unsafe { (*input.io).direct = 1 };
        Ok(input)
    }

    /// Has FFmpeg keep so many places at most. Whenever there are as many it gives up every other one.
    #[cfg(test)]
    pub fn keep_few_places(&mut self, most: usize) {
        // SAFETY: the context is open, and FFmpeg only looks at this.
        unsafe { (*self.context).max_index_size = (most * size_of::<AVIndexEntry>()) as _ };
    }

    /// Gives up all that was read so far.
    #[cfg(test)]
    pub fn forget_opening(&mut self) {
        // SAFETY: as above.
        unsafe { (*self.cursor).opening = Opening { stretches: Vec::new(), is_over: true } };
    }

    fn open_with(
        bytes: Arc<dyn ByteSource>,
        size: u64,
        configure: impl FnOnce(&mut AVFormatContext),
    ) -> Result<Self, MediaError> {
        let cursor = Box::into_raw(Box::new(Cursor {
            bytes,
            size,
            position: 0,
            failure: None,
            opening: Opening::default(),
            latest: Some(Latest::default()),
        }));
        // SAFETY: each pointer is FFmpeg's own, checked before it is used, and freed by `drop` whatever happens next:
        // `input` owns them from the start.
        unsafe {
            let buffer = av_malloc(READ_SIZE as usize).cast::<u8>();
            let io = avio_alloc_context(buffer, READ_SIZE, 0, cursor.cast(), Some(read), None, Some(seek));
            let mut input = Self {
                context: ptr::null_mut(),
                io,
                cursor,
                stream: 0,
                is_chained: false,
                page: None,
                left: 0,
                ahead: VecDeque::new(),
                first_place: 0,
                beginning: None,
                first: [0; 4],
                duration: 0,
                index: Vec::new(),
                steady: None,
                contents: None,
                estimate: None,
                is_within_estimate: false,
                estimates: 0,
                near: READ_SIZE as u64,
            };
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
            if input.is_ogg() {
                input.is_chained = input.ends_with_another_recording()?;
            } else {
                (*cursor).latest = None;
            }
            let described = avformat_find_stream_info(input.context, ptr::null_mut());
            check(described).map_err(|code| input.failure_or(|| MediaError::Corrupt(message(code))))?;
            // A file that was cut off in transit is no smaller file.
            if let Some(failure) = input.take_failure() {
                return Err(failure);
            }
            input.select_audio()?;
            input.find_index();
            if input.is_matroska() && !input.is_indexed() {
                input.borrow_places();
                input.find_index();
            }
            Ok(input)
        }
    }

    /// Whether an Ogg file ends with another recording than it begins with. All streams of a recording begin before anything else of it.
    /// So another one at the end belongs to another recording.
    ///
    /// FFmpeg has just read both ends. What is looked at here is among that, so that nothing more is read.
    fn ends_with_another_recording(&mut self) -> Result<bool, MediaError> {
        let (mut streams, mut at, size) = (Vec::new(), 0, self.size());
        while let header = self.look_at(at..size.min(at + ogg::LARGEST_HEADER))?
            && let Some(page) = Page::parse(&header, at).filter(|page| page.begins_stream)
        {
            streams.push(page.stream);
            at = page.end.min(size);
        }
        let end = self.look_at(size.saturating_sub(ogg::LARGEST_PAGE)..size)?;
        Ok(!streams.is_empty() && ogg::last_page(&end).is_some_and(|last| !streams.contains(&last.stream)))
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

    pub fn is_ogg(&self) -> bool {
        self.container() == "ogg"
    }

    /// Whether it is an Ogg file with several recordings, one after the other. Only the first one is what this says it is.
    pub fn is_chained(&self) -> bool {
        self.is_chained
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

    /// Whether places all over the audio are known, so that there is one close before any other.
    pub fn is_indexed(&self) -> bool {
        !self.index.is_empty()
    }

    /// Takes note of the places that FFmpeg knows by now, if it is a Matroska file and they are all over the audio.
    fn find_index(&mut self) {
        if self.is_matroska() && !self.is_indexed() {
            self.index = Some(self.places(self.stream)).filter(|places| self.are_all_over(places)).unwrap_or_default();
        }
    }

    fn are_all_over(&self, places: &[AVIndexEntry]) -> bool {
        let unit = self.stream().time_base;
        let seconds = |place: &AVIndexEntry| place.timestamp as f64 * f64::from(unit.num) / f64::from(unit.den);
        let places: Vec<_> = places.iter().map(seconds).collect();
        let Some(first) = places.first() else { return false };
        // Nothing in the media is longer than all of it.
        let Some(length) = self.seconds(*first).or(self.seconds_of_all()) else { return false };
        let end = first + length;
        let next = places[1..].iter().chain([&end]);
        let longest = (length / 2.0).min(LONGEST_CLUSTER);
        places.iter().zip(next).all(|(place, next)| next - place <= longest)
    }

    /// The places in a stream that FFmpeg knows by now, in order.
    fn places(&self, stream: usize) -> Vec<AVIndexEntry> {
        // SAFETY: the stream is one of the context's, and an entry is there until something else is done with that.
        unsafe {
            let stream = *self.format().streams.add(stream);
            (0..avformat_index_get_entries_count(stream))
                .map(|index| *avformat_index_get_entry(stream, index))
                .collect()
        }
    }

    /// Adds to the places in the audio that FFmpeg knows, for it to begin there instead of anywhere before.
    pub fn add_place(&mut self, place: i64, timestamp: i64) {
        // SAFETY: as in `places`. If there is no memory for it nothing is added.
        unsafe {
            av_add_index_entry(*self.format().streams.add(self.stream), place, timestamp, 0, 0, AVINDEX_KEYFRAME)
        };
    }

    /// Has FFmpeg know the last place of the index at or before `timestamp`, and the one after that. Without the latter it would read
    /// on until it has found another one.
    fn recall_index(&mut self, timestamp: i64) {
        let after = self.index.partition_point(|place| place.timestamp <= timestamp);
        let places = self.index[after.saturating_sub(1)..].iter().take(2);
        for (place, timestamp) in places.map(|place| (place.pos, place.timestamp)).collect::<Vec<_>>() {
            self.add_place(place, timestamp);
        }
    }

    /// Has the places in other streams stand for places in the audio. What is played at the same time is close together in a file,
    /// and where there is a video, often only that is indexed.
    fn borrow_places(&mut self) {
        let unit = self.stream().time_base;
        let others = self.streams().filter(|(index, _)| *index != self.stream);
        let places = others.flat_map(|(index, stream)| {
            // SAFETY: plain arithmetic on valid fractions.
            let timestamp = |place: &AVIndexEntry| unsafe { av_rescale_q(place.timestamp, stream.time_base, unit) };
            self.places(index).into_iter().map(move |place| (place.pos, timestamp(&place)))
        });
        for (place, timestamp) in places.collect::<Vec<_>>() {
            self.add_place(place, timestamp);
        }
    }

    /// How many seconds the audio has, where the container only says how long all of it is together. It begins `start` seconds
    /// into the media.
    pub fn seconds(&self, start: f64) -> Option<f64> {
        let (format, stream) = (self.format(), self.stream());
        // SAFETY: both dictionaries belong to the context, which is open.
        let tag = |key| unsafe { tag(stream.metadata, key) };
        let stated = if self.streams().count() == 1 {
            self.seconds_of_all()?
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

    /// How many seconds all of the media has together.
    fn seconds_of_all(&self) -> Option<f64> {
        u64::try_from(self.format().duration).ok().map(|duration| duration as f64 / AV_TIME_BASE)
    }

    /// Reads the next packet of the audio stream into `packet`, which holds none; `false` at the end.
    pub fn read(&mut self, packet: *mut AVPacket) -> Result<bool, MediaError> {
        if !self.is_ogg() {
            return self.read_next(packet);
        }
        if self.ahead.is_empty() {
            self.read_page()?;
        }
        let Some(next) = self.ahead.pop_front() else { return Ok(false) };
        // SAFETY: both are valid, and the caller's holds nothing.
        unsafe { av_packet_move_ref(packet, next.0) };
        Ok(true)
    }

    /// Reads what ends on the next page of an Ogg file, which FFmpeg has read as a whole by the first packet.
    ///
    /// FFmpeg concludes something else from the pages for each codec, and is not exact about how much an encoder put behind the sound.
    /// So each packet is given the timestamp that it has if the last one ends when the page says. Where it is [padded](Self::is_padded) that is not
    /// known.
    fn read_page(&mut self) -> Result<(), MediaError> {
        loop {
            let packet = Packet::new()?;
            if !self.read_next(packet.0)? {
                break;
            }
            // SAFETY: the packet was just read, and nothing else uses it.
            let read = unsafe { &mut *packet.0 };
            self.turn_page(read.pos.max(0) as u64)?;
            (read.pts, read.dts) = (AV_NOPTS_VALUE, AV_NOPTS_VALUE);
            self.keep_padding(read);
            self.ahead.push_back(packet);
            if self.left == 0 {
                break;
            }
        }
        let page = self.page.filter(|page| self.left == 0 && !self.is_padded(*page));
        let Some(mut timestamp) = page.and_then(|page| self.end_of_page(page)) else { return Ok(()) };
        for packet in self.ahead.iter().rev() {
            // SAFETY: as above.
            let packet = unsafe { &mut *packet.0 };
            timestamp -= packet.duration.max(0);
            packet.pts = timestamp;
        }
        Ok(())
    }

    /// Has the decoder give out what an encoder put before and behind the sound as well.
    fn keep_padding(&self, packet: &mut AVPacket) {
        for index in 0..packet.side_data_elems as usize {
            // SAFETY: the packet has so many of these, and each has a size of its own.
            let more = unsafe { &*packet.side_data.add(index) };
            if more.type_ == AV_PKT_DATA_SKIP_SAMPLES && more.size >= 8 {
                // SAFETY: it has so many bytes.
                let numbers = unsafe { slice::from_raw_parts_mut(more.data, 8) };
                // How much comes before the sound is also told by the header. But only FFmpeg sees another header on the way.
                let behind = if packet.pos == self.first_place { 0 } else { 4 };
                numbers[behind..].fill(0);
            }
        }
    }

    /// As [`read`](Self::read), as FFmpeg gives it.
    fn read_next(&mut self, packet: *mut AVPacket) -> Result<bool, MediaError> {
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
                        if self.beginning.is_none() {
                            self.beginning = Some(timestamp);
                            if self.is_ogg() {
                                // SAFETY: as above.
                                self.first_place = unsafe { (*packet).pos };
                                self.beginning = Some(BEGINNING);
                                self.add_place(self.first_place, BEGINNING);
                            }
                            // SAFETY: as above.
                            self.look_around(unsafe { &*packet })
                                // SAFETY: as above.
                                .inspect_err(|_| unsafe { av_packet_unref(packet) })?;
                            // SAFETY: as in `size`.
                            unsafe { (*self.cursor).opening.is_over = true };
                        }
                        if let Some(estimate) = self.estimate.filter(|_| self.is_within_estimate) {
                            // SAFETY: as above.
                            let packet = unsafe { &mut *packet };
                            for timestamp in [&mut packet.pts, &mut packet.dts] {
                                *timestamp -= if *timestamp == AV_NOPTS_VALUE { 0 } else { estimate.offset };
                            }
                        }
                        return Ok(true);
                    }
                    // SAFETY: as above.
                    unsafe { av_packet_unref(packet) };
                }
                code => return Err(MediaError::Corrupt(message(code))),
            }
        }
    }

    /// Finds out from the `first` packet, and what is close to it, how others can be found if FFmpeg has no way to do that.
    fn look_around(&mut self, first: &AVPacket) -> Result<(), MediaError> {
        self.steady = Steady::measure(self, first)?;
        let states_length = self.format().duration_estimation_method == AVFMT_DURATION_FROM_STREAM;
        let (Ok(place), false) = (u64::try_from(first.pos), first.data.is_null()) else { return Ok(()) };
        if self.is_steady() || self.container() != "mp3" || !states_length || first.size < 4 || first.duration <= 0 {
            return Ok(());
        }
        // SAFETY: a packet that was read holds so many bytes.
        self.first.copy_from_slice(unsafe { slice::from_raw_parts(first.data, 4) });
        self.duration = first.duration;
        // FFmpeg has just read the tag, which is right before the first packet. What comes before that may be a large picture.
        let (start, bytes) = self.kept_before(place, LONGEST_TAG);
        self.contents = Contents::find(&bytes, start).filter(|contents| contents.is_within(self.size()));
        Ok(())
    }

    /// The page of an Ogg file on which the last packet ended.
    pub fn page(&self) -> Option<Page> {
        self.page
    }

    /// Whether the sound on a page of an Ogg file can go on for longer than the page says. Only FLAC needs nothing to fill up its last
    /// packet.
    pub fn is_padded(&self, page: Page) -> bool {
        page.ends_stream && self.codec() != "flac"
    }

    /// Whether another packet ends there.
    pub fn is_within_page(&self) -> bool {
        !self.ahead.is_empty()
    }

    /// The timestamp at which a page of an Ogg file ends, if it says so.
    pub fn end_of_page(&self, page: Page) -> Option<i64> {
        // SAFETY: an open stream has codec parameters.
        let delay = unsafe { (*self.stream().codecpar).initial_padding };
        // Opus counts the encoder's delay in, and for others it is not known.
        Some(page.time).filter(|time| *time >= 0).map(|time| time - i64::from(delay))
    }

    /// Follows the packets through the pages of an Ogg file to the one on which the next packet ends, which begins at `place`.
    fn turn_page(&mut self, place: u64) -> Result<(), MediaError> {
        if self.left > 0 && self.page.is_some_and(|page| page.at == place) {
            self.left -= 1;
            return Ok(());
        }
        // The first one that ends on a page may have begun on one before.
        let next = match self.page.filter(|_| self.left == 0) {
            Some(last) => self.page_with_an_end(last.end, last.stream)?,
            None => None,
        };
        let next = next.filter(|page| page.at == place || page.is_continued && place < page.at);
        let (page, packets) = match next {
            Some(page) => (Some(page), page.packets),
            None => self.begin_at_page(place)?,
        };
        (self.page, self.left) = (page, packets - 1);
        if let Some(page) = page {
            // SAFETY: as in `size`.
            let latest = unsafe { (*self.cursor).latest.as_mut() };
            latest.into_iter().for_each(|latest| latest.drop_before(page.end));
        }
        Ok(())
    }

    /// The page on which the first packet ends when it is read from the page at `place` on, and how many there are of which the last
    /// part is there.
    fn begin_at_page(&mut self, place: u64) -> Result<(Option<Page>, usize), MediaError> {
        let Some(page) = self.header(place)? else { return Ok((None, 1)) };
        // FFmpeg leaves out the rest of a packet that began before.
        let packets = page.packets - usize::from(page.is_continued && page.packets > 0);
        if packets > 0 {
            return Ok((Some(page), packets));
        }
        let page = self.page_with_an_end(page.end, page.stream)?;
        Ok((page, page.map_or(1, |page| page.packets)))
    }

    /// The first page of a stream from `place` on where a packet ends, of those that FFmpeg has read. Large ones go on over several pages.
    fn page_with_an_end(&mut self, mut place: u64, stream: u32) -> Result<Option<Page>, MediaError> {
        // SAFETY: the context is open.
        let end = unsafe { avio_seek(self.io, 0, libc::SEEK_CUR) }.max(0) as u64;
        while place < end
            && let Some(page) = self.header(place)?
        {
            if page.stream == stream && page.packets > 0 {
                return Ok(Some(page));
            }
            place = page.end;
        }
        Ok(None)
    }

    /// The page at `place`, by its header.
    fn header(&mut self, place: u64) -> Result<Option<Page>, MediaError> {
        // SAFETY: as in `size`.
        let latest = unsafe { (*self.cursor).latest.take() };
        let page = latest.as_ref().and_then(|latest| Page::parse(latest.from(place)?, place));
        let page = match page {
            None => self.look_at(place..place + ogg::LARGEST_HEADER).map(|bytes| Page::parse(&bytes, place)),
            page => Ok(page),
        };
        // SAFETY: as above.
        unsafe { (*self.cursor).latest = latest };
        page
    }

    /// How far off an [estimated](Self::seek_near) place can be at most, if there are any.
    pub fn error(&self) -> Option<Duration> {
        let (packets, unit) = (self.contents.as_ref()?.error(), self.stream().time_base);
        let seconds = packets as f64 * self.duration as f64 * f64::from(unit.num) / f64::from(unit.den);
        Some(Duration::from_secs_f64(seconds))
    }

    /// The timestamp at which the last packet ends, if the media says how many there are.
    pub fn end_of_packets(&self) -> Option<i64> {
        self.contents.as_ref().map(|contents| self.timestamp_of(contents.packets()))
    }

    /// The timestamp of the packet with a number.
    fn timestamp_of(&self, packet: u64) -> i64 {
        self.beginning().unwrap_or(0) + packet as i64 * self.duration
    }

    /// Whether the place of every packet can be calculated, for all that is known.
    pub fn is_steady(&self) -> bool {
        self.steady.is_some()
    }

    /// Up to `most` of the bytes right before `place`, as far as they are still there from opening the media, and where they begin.
    /// Nothing is read for this.
    pub fn kept_before(&self, place: u64, most: u64) -> (u64, Vec<u8>) {
        // SAFETY: as in `size`.
        unsafe { (*self.cursor).opening.before(place, most) }
    }

    /// How many bytes there are in all.
    pub fn size(&self) -> u64 {
        // SAFETY: the cursor lives as long as `self`, and FFmpeg uses it only during the calls to it.
        unsafe { (*self.cursor).size }
    }

    /// The bytes in a part of the file, as far as there are any. FFmpeg goes on from where it was.
    pub fn look_at(&mut self, part: Range<u64>) -> Result<Vec<u8>, MediaError> {
        // SAFETY: the context is open.
        let next = unsafe { avio_seek(self.io, 0, libc::SEEK_CUR) };
        let bytes = self.turn_to(part)?;
        // SAFETY: as above.
        unsafe { avio_seek(self.io, next, libc::SEEK_SET) };
        Ok(bytes)
    }

    /// The bytes in a part of the file, as far as there are any. FFmpeg has to be sent elsewhere after this, and does not read the
    /// same again if that is where they are.
    pub fn turn_to(&mut self, part: Range<u64>) -> Result<Vec<u8>, MediaError> {
        let mut bytes = vec![0; (part.end - part.start) as usize];
        // SAFETY: the context is open, and `bytes` has room for as many as are asked for.
        let read = unsafe {
            match avio_seek(self.io, part.start as i64, libc::SEEK_SET) {
                0.. => avio_read(self.io, bytes.as_mut_ptr(), bytes.len() as c_int),
                _ => 0,
            }
        };
        bytes.truncate(read.max(0) as usize);
        self.take_failure().map_or(Ok(bytes), Err)
    }

    /// Whether hardly anything has to be read to get to `place`, which is that of `timestamp`, from the last one before it that
    /// FFmpeg knows.
    pub fn is_near(&self, place: u64, timestamp: i64) -> bool {
        self.known_before(timestamp).is_some_and(|known| known.pos as u64 + self.near >= place)
    }

    /// The last place at or before `timestamp` that FFmpeg knows.
    fn known_before(&self, timestamp: i64) -> Option<AVIndexEntry> {
        // SAFETY: as in `places`.
        unsafe {
            let stream = *self.format().streams.add(self.stream);
            avformat_index_get_entry_from_timestamp(stream, timestamp, AVSEEK_FLAG_BACKWARD).as_ref().copied()
        }
    }

    /// Moves to the last place the audio can be decoded from at or before `timestamp`.
    pub fn seek(&mut self, timestamp: i64) -> Result<(), MediaError> {
        // There is nothing before the first packet, and some demuxers refuse to look for it.
        let beginning = self.beginning.unwrap_or(i64::MIN);
        let timestamp = timestamp.max(beginning);
        self.correct_estimate();
        self.estimate = self.estimate.filter(|estimate| estimate.error.is_some());
        self.is_within_estimate = false;
        if let Some(estimate) = self.estimate
            && estimate.offset + timestamp >= estimate.beginning
        {
            return self.go_within(estimate, timestamp);
        }
        // FFmpeg's demuxer for CAF goes back to the first frame that is heard, and not to the encoder's delay before it, without
        // which that frame does not come out right. The one for Matroska goes there, but has the delay cut off only once.
        if self.container() == "caf" && timestamp < 0 || self.is_matroska() && timestamp == beginning {
            // SAFETY: the cursor lives as long as `self`, and FFmpeg uses it only during the calls to it.
            let (bytes, size) = unsafe { ((*self.cursor).bytes.clone(), (*self.cursor).size) };
            let mut again = Self::open(bytes, size)?;
            // It is the same file, of which more may be known by now than when it was opened.
            again.index = std::mem::take(&mut self.index);
            *self = again;
            return Ok(());
        }
        if let Some(steady) = self.steady.take() {
            self.steady = steady.point_out(self, timestamp)?;
        }
        self.recall_index(timestamp);
        self.send_to(timestamp)?;
        // Of some files FFmpeg reads the index only for the first seek.
        self.find_index();
        if self.estimates > 0 {
            // FFmpeg reads on from the last place it knows to find another one. But now that was where an estimate led.
            self.read_up_to(timestamp)?;
            self.send_to(timestamp)?;
        }
        Ok(())
    }

    /// As [`seek`](Self::seek), but to about `timestamp`, if that could only be found by reading everything before it. Says whether
    /// that is so. Then the packets have timestamps that go on from there.
    pub fn seek_near(&mut self, timestamp: i64) -> Result<bool, MediaError> {
        self.correct_estimate();
        let entry = self.contents.as_ref().and_then(|contents| {
            let packet = (timestamp - self.beginning().unwrap_or(0)).max(0) / self.duration;
            contents.before(packet as u64).map(|entry| (entry, contents.packets_between_entries()))
        });
        let Some(((packet, place), between)) = entry else { return self.seek(timestamp).map(|()| false) };
        // From an entry of the table it is read on up to the target. So any place will do that is no further from that.
        let is_known = |offset: i64| {
            let reach = between as i64 * self.duration;
            self.known_before(offset + timestamp).is_some_and(|known| known.timestamp >= offset + timestamp - reach)
        };
        if let Some(estimate) = self.estimate.filter(|estimate| is_known(estimate.offset)) {
            return self.go_within(estimate, timestamp).map(|()| estimate.error.is_none());
        }
        // Nor is it worth an error if the right place is about as far as the next read goes.
        if is_known(0) || self.is_near(place, timestamp) {
            return self.seek(timestamp).map(|()| false);
        }
        let bytes = self.turn_to(place..place + ENOUGH_FOR_A_PACKET)?;
        // SAFETY: an open stream has codec parameters.
        let sample_rate = unsafe { (*self.stream().codecpar).sample_rate }.max(1);
        // SAFETY: plain arithmetic on valid fractions.
        let frames =
            unsafe { av_rescale_q(self.duration, self.stream().time_base, AVRational { num: 1, den: sample_rate }) };
        let Some(at) = find_packet(&bytes, &self.first, frames, sample_rate as u32) else {
            return self.seek(timestamp).map(|()| false);
        };
        self.estimates += 1;
        let offset = self.estimates * APART;
        let place = (place + at as u64) as i64;
        let estimate = Estimate { place, beginning: offset + self.timestamp_of(packet), offset, error: None };
        self.estimate = Some(estimate);
        self.go_within(estimate, timestamp).map(|()| true)
    }

    /// Goes back to what was read since the last seek, by the timestamp it had then.
    pub fn resume(&mut self, timestamp: i64) -> Result<(), MediaError> {
        match self.estimate.filter(|_| self.is_within_estimate) {
            Some(estimate) => self.go_within(estimate, timestamp),
            None => self.seek(timestamp),
        }
    }

    /// Whether what is read is in a stretch that an estimate led to.
    pub fn is_within_estimate(&self) -> bool {
        self.is_within_estimate
    }

    /// Takes note of how much later the timestamps should have been in the stretch that an estimate led to. They are from the next
    /// seek on.
    pub fn note_error(&mut self, later: i64) {
        if let Some(estimate) = &mut self.estimate {
            estimate.error = Some(later);
        }
    }

    fn correct_estimate(&mut self) {
        if let Some(Estimate { offset, error: Some(error), .. }) = &mut self.estimate {
            *offset -= std::mem::take(error);
        }
    }

    fn go_within(&mut self, estimate: Estimate, timestamp: i64) -> Result<(), MediaError> {
        self.is_within_estimate = true;
        // Any place before this is in another stretch. FFmpeg may have forgotten this one: whenever it knows too many it gives up
        // every other one.
        self.add_place(estimate.place, estimate.beginning);
        self.send_to((estimate.offset + timestamp).max(estimate.beginning))
    }

    /// Reads the packets up to the one at `timestamp`, for FFmpeg to know where they are.
    fn read_up_to(&mut self, timestamp: i64) -> Result<(), MediaError> {
        // SAFETY: the packet is this function's own.
        unsafe {
            let mut packet = av_packet_alloc();
            if packet.is_null() {
                return Err(io::Error::from(io::ErrorKind::OutOfMemory).into());
            }
            let mut more = Ok(true);
            while matches!(more, Ok(true)) {
                more = self.read(packet).map(|is_one| is_one && (*packet).pts < timestamp);
                av_packet_unref(packet);
            }
            av_packet_free(&mut packet);
            more.map(|_| ())
        }
    }

    /// Has FFmpeg go to the last place it can find at or before `timestamp`.
    fn send_to(&mut self, timestamp: i64) -> Result<(), MediaError> {
        (self.page, self.left) = (None, 0);
        self.ahead.clear();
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
    fn the_index_is_called_tags_however_slowly_it_is_read() {
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/mka-ac3.mka")).unwrap();
        let mut expected = bytes.clone();
        matroska::call_index_tags(&mut expected);
        assert_ne!(expected, bytes);
        for most in [1, 3, 64, 121, 5_000, bytes.len()] {
            let source = Slow(bytes.clone(), most);
            let (mut opening, mut read) = (Opening::default(), Vec::new());
            while read.len() < bytes.len() {
                let mut buffer = vec![0; bytes.len() - read.len()];
                let count = opening.read(&source, read.len() as u64, &mut buffer).unwrap();
                read.extend_from_slice(&buffer[..count]);
            }
            assert!(read == expected && opening.stretches == [(0, read)], "{most} at once");
        }
    }

    #[test]
    fn what_is_read_to_open_a_media_is_kept_until_it_is_no_longer_needed() {
        let size = READ_SIZE as usize;
        let bytes: Vec<u8> = (0..30 * size).map(|at| (at / 1_000) as u8).collect();
        let source = Slow(bytes.clone(), size);
        let mut opening = Opening::default();
        let read = |opening: &mut Opening, position: usize| {
            let mut buffer = vec![0; size];
            let count = opening.read(&source, position as u64, &mut buffer).unwrap();
            assert!(count > 0 && buffer[..count] == bytes[position..][..count], "at {position}");
            count
        };
        // What was read before is given out as far as it goes.
        assert_eq!(read(&mut opening, 0), size);
        assert_eq!(read(&mut opening, 5 * size), size);
        assert_eq!((read(&mut opening, 100), read(&mut opening, 6 * size - 1)), (size - 100, 1));
        assert_eq!(opening.stretches.len(), 2);
        // The first stretch and the last ones are kept.
        for number in 6..20 {
            read(&mut opening, number * size);
        }
        let kept: Vec<_> = opening.stretches.iter().map(|(start, _)| *start as usize / size).collect();
        assert_eq!(kept, [0, 13, 14, 15, 16, 17, 18, 19]);
        opening.is_over = true;
        assert_eq!(read(&mut opening, 18 * size + 1), size - 1);
        assert_eq!(opening.stretches.len(), KEPT);
        read(&mut opening, 20 * size);
        assert!(opening.stretches.is_empty());
    }

    #[test]
    fn what_was_kept_is_found_backwards_from_where_it_ends() {
        let stretches =
            vec![(0, vec![9; 10]), (100, (100..110).collect()), (110, (110..130).collect()), (140, vec![7; 5])];
        let opening = Opening { stretches, is_over: false };
        assert_eq!(opening.before(128, 5), (123, (123..128).collect()));
        // Over from one to the other, and up to where nothing was kept.
        assert_eq!(opening.before(115, 10), (105, (105..115).collect()));
        assert_eq!(opening.before(130, 100), (100, (100..130).collect()));
        assert_eq!(opening.before(4, 100), (0, vec![9; 4]));
        assert_eq!((opening.before(140, 10), opening.before(0, 10)), ((140, vec![]), (0, vec![])));
    }

    #[test]
    fn what_was_read_last_is_kept_in_one_piece() {
        let mut latest = Latest { position: 10, bytes: vec![] };
        latest.add(10, &[1, 2, 7]);
        latest.add(12, &[3]);
        latest.add(13, &[4]);
        assert_eq!((latest.from(12), latest.from(14)), (Some(&[3, 4][..]), Some(&[][..])));
        assert_eq!((latest.from(9), latest.from(15)), (None, None));
        latest.drop_before(13);
        assert_eq!((latest.from(12), latest.from(13)), (None, Some(&[4][..])));
        latest.drop_before(5);
        latest.add(14, &vec![6; LATEST]);
        assert_eq!((latest.from(13), latest.from(14).map(<[_]>::len)), (None, Some(LATEST)));
    }

    #[test]
    fn a_large_part_is_not_kept() {
        let size = READ_SIZE as usize + 1;
        let mut opening = Opening::default();
        assert_eq!(opening.read(&Slow(vec![7; size], size), 0, &mut vec![0; size]).unwrap(), size);
        assert!(opening.stretches.is_empty());
    }
}

//! **The tape**: the one unbroken run of sound the output plays.
//!
//! Everything the engine plays is written onto one tape, item after item, and the output reads it from one end to the
//! other. Every frame has a number that is never used twice, and that number is the only clock the engine has: where an
//! item is, when it ends and when the next one begins are all questions about frame numbers.
//!
//! Three parties work on a tape at the same time:
//!
//! | party | handle | what it does |
//! |---|---|---|
//! | the output's callback | [`TapeReader`] | claims the next frames and copies them out |
//! | the recorder | [`TapeWriter`] | writes frames at the end |
//! | the session | [`TapeEditor`] | cuts off what is written but not claimed, when the listener's plans change |
//!
//! A cut and a claim may race for the same frames, and exactly one of them has to win: a revoked item must not be heard,
//! and a claimed one must not be reported as revoked. So how far the tape is claimed and how far it is written share one
//! atomic word, and whoever changes that word first decides. Two more things are decided with them:
//!
//! - The word counts the cuts (the tape's [`Edition`]). A writer that was still busy with what has been cut off finds the
//!   edition changed and can add nothing more to it.
//! - The word says whether the tape is *open* to the reader. Cutting everything off closes it in the same step, so the
//!   sound that is written next waits until the output has thrown away what it still held of the old, instead of being
//!   thrown away with it.
//!
//! The reader never waits for anyone. Its exchange fails only when one of the others changed the word in the same
//! instant, which they do a few times per second at most.

#[cfg(loom)]
use loom::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
#[cfg(not(loom))]
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// Bits of a frame number that the shared word keeps. They tell twice as many apart as a tape can hold, so the full number
/// follows from any recent one ([`widen`]).
const INDEX_BITS: u32 = 24;
const INDEX_MASK: u64 = (1 << INDEX_BITS) - 1;

/// The most frames a tape can hold.
const MAX_FRAMES: usize = 1 << (INDEX_BITS - 1);

const EDITION_SHIFT: u32 = 2 * INDEX_BITS;
const EDITION_MASK: u64 = 0x7fff;
const OPEN_SHIFT: u32 = 63;

/// Which of the tape's versions something is about. Every cut begins a new one, and a tape that takes the place of another
/// goes on counting where that one stopped ([`TapeEditor::cut_after`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Edition(u16);

impl Edition {
    fn next(self) -> Self {
        Self((self.0 + 1) & EDITION_MASK as u16)
    }
}

/// What the three parties agree on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Word {
    /// Up to where the tape is claimed.
    claimed: u64,
    /// Up to where it is written.
    written: u64,
    edition: Edition,
    /// Whether the reader may claim anything.
    open: bool,
}

impl Word {
    fn pack(self) -> u64 {
        self.claimed & INDEX_MASK
            | (self.written & INDEX_MASK) << INDEX_BITS
            | u64::from(self.edition.0) << EDITION_SHIFT
            | u64::from(self.open) << OPEN_SHIFT
    }

    fn unpack(word: u64) -> Self {
        Self {
            claimed: word & INDEX_MASK,
            written: word >> INDEX_BITS & INDEX_MASK,
            edition: Edition((word >> EDITION_SHIFT & EDITION_MASK) as u16),
            open: word >> OPEN_SHIFT == 1,
        }
    }

    /// Frames written and not claimed.
    fn unread(self) -> usize {
        (self.written.wrapping_sub(self.claimed) & INDEX_MASK) as usize
    }
}

/// The first frame number from `past` on whose low bits are `index`.
fn widen(index: u64, past: u64) -> u64 {
    past + (index.wrapping_sub(past) & INDEX_MASK)
}

struct Tape {
    channels: usize,
    samples: cells::Cells,
    word: AtomicU64,
    /// The first frame the reader may still be copying: it is done with everything before.
    released: AtomicU64,
}

impl Tape {
    fn frames(&self) -> usize {
        self.samples.len() / self.channels
    }

    /// Calls `each` with where `count` frames from `frame` on lie in the ring: one run, or two where they wrap around it.
    /// A run is given as its first sample, the offset into the frames asked for, and its length, all in samples.
    fn runs(&self, frame: u64, count: usize, mut each: impl FnMut(usize, usize, usize)) {
        let start = (frame as usize) & (self.frames() - 1);
        let first = count.min(self.frames() - start);
        each(start * self.channels, 0, first * self.channels);
        if count > first {
            each(0, first * self.channels, (count - first) * self.channels);
        }
    }
}

/// Makes an empty tape, closed to the reader, for frames of `channels` samples. It holds at least `frames` of them,
/// within what a tape can hold at all.
pub(crate) fn tape(channels: usize, frames: usize) -> (TapeWriter, TapeReader, TapeEditor) {
    assert!(channels > 0, "a frame has at least one sample");
    let frames = frames.clamp(1, MAX_FRAMES).next_power_of_two();
    let tape = Arc::new(Tape {
        channels,
        samples: cells::Cells::new(frames * channels),
        word: AtomicU64::new(0),
        released: AtomicU64::new(0),
    });
    (
        TapeWriter { tape: tape.clone(), written: 0, edition: Edition(0) },
        TapeReader { tape: tape.clone(), claimed: 0 },
        TapeEditor { tape },
    )
}

/// Where the tape ends after a cut: the writer goes on from here ([`TapeWriter::resume`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cut {
    /// The first frame that will be written after the cut.
    pub frame: u64,
    /// The edition the cut began.
    pub edition: Edition,
}

/// The tape was cut since this writer last resumed: what it was writing is not wanted any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WasCut;

/// The recorder's end of a tape.
pub(crate) struct TapeWriter {
    tape: Arc<Tape>,
    written: u64,
    edition: Edition,
}

impl TapeWriter {
    /// The number the next written frame will get.
    pub fn end(&self) -> u64 {
        self.written
    }

    /// The edition this writer writes.
    pub fn edition(&self) -> Edition {
        self.edition
    }

    /// How many frames the tape can hold.
    pub fn capacity(&self) -> usize {
        self.tape.frames()
    }

    /// How many frames are written and not claimed by the reader.
    pub fn unread(&self) -> usize {
        Word::unpack(self.tape.word.load(Ordering::Relaxed)).unread()
    }

    /// Writes as many whole frames of `samples` as there is room for, and says how many that was.
    pub fn write(&mut self, samples: &[f32]) -> Result<usize, WasCut> {
        let released = self.tape.released.load(Ordering::Acquire);
        let room = self.tape.frames() - (self.written - released) as usize;
        let count = (samples.len() / self.tape.channels).min(room);
        if count > 0 {
            self.tape.runs(self.written, count, |at, from, len| {
                // SAFETY: these frames lie past everything written, so the reader cannot claim them before the exchange
                // below succeeds, and within `room`, so it has finished copying what the ring held there before. No
                // one else writes samples: there is one `TapeWriter`.
                unsafe { self.tape.samples.put(at, &samples[from..from + len]) }
            });
        }
        let mut word = self.tape.word.load(Ordering::Relaxed);
        loop {
            let now = Word::unpack(word);
            if now.edition != self.edition {
                return Err(WasCut);
            }
            let next = Word { written: self.written + count as u64, ..now };
            match self.tape.word.compare_exchange_weak(word, next.pack(), Ordering::Release, Ordering::Relaxed) {
                Ok(_) => break,
                Err(changed) => word = changed,
            }
        }
        self.written += count as u64;
        Ok(count)
    }

    /// Goes on writing where `cut` ended the tape.
    pub fn resume(&mut self, cut: Cut) {
        self.written = cut.frame;
        self.edition = cut.edition;
    }
}

/// What a [`TapeReader::read`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Claim {
    /// The number of the first frame copied, or of the next one there will be when there was none.
    pub from: u64,
    /// How many frames were copied.
    pub frames: usize,
}

/// The output's end of a tape.
pub(crate) struct TapeReader {
    tape: Arc<Tape>,
    claimed: u64,
}

impl TapeReader {
    /// Copies the next frames into `out`, as many as it holds and the tape has. A closed tape has none.
    ///
    /// For the output's callback: takes no lock, allocates nothing, and waits for no one.
    pub fn read(&mut self, out: &mut [f32]) -> Claim {
        let wanted = out.len() / self.tape.channels;
        let mut word = self.tape.word.load(Ordering::Acquire);
        let count = loop {
            let now = Word::unpack(word);
            let count = if now.open { wanted.min(now.unread()) } else { 0 };
            if count == 0 {
                break 0;
            }
            let next = Word { claimed: self.claimed + count as u64, ..now };
            match self.tape.word.compare_exchange_weak(word, next.pack(), Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break count,
                Err(changed) => word = changed,
            }
        };
        let claim = Claim { from: self.claimed, frames: count };
        if count > 0 {
            self.tape.runs(claim.from, count, |at, from, len| {
                // SAFETY: the exchange above claimed these frames after the writer's had published them. The writer does
                // not touch them again before they are released below, and a cut never reaches behind a claim.
                unsafe { self.tape.samples.get(at, &mut out[from..from + len]) }
            });
            self.claimed += count as u64;
            self.tape.released.store(self.claimed, Ordering::Release);
        }
        claim
    }
}

/// The session's view of a tape: how far it is, and the scissors.
pub(crate) struct TapeEditor {
    tape: Arc<Tape>,
}

impl TapeEditor {
    /// How far the tape is claimed and how far it is written, as full frame numbers.
    fn ends(&self) -> (u64, u64) {
        // In this order: what was released before the word was read had been claimed by then, and so lies behind that.
        let released = self.tape.released.load(Ordering::Acquire);
        let word = Word::unpack(self.tape.word.load(Ordering::Acquire));
        let claimed = widen(word.claimed, released);
        (claimed, claimed + word.unread() as u64)
    }

    /// How many frames the tape can hold.
    pub fn capacity(&self) -> usize {
        self.tape.frames()
    }

    /// The first frame the output has not taken.
    pub fn claimed(&self) -> u64 {
        self.ends().0
    }

    /// The first frame that is not written.
    pub fn written(&self) -> u64 {
        self.ends().1
    }

    /// Cuts off everything the output has not taken, and closes the tape to it.
    pub fn cut_unread(&self) -> Cut {
        self.cut_everything(Edition::next)
    }

    /// The same for a new tape, whose first edition is the one after `last`. So nobody who was still busy with the tape
    /// before it can be taken to speak about this one.
    pub fn cut_after(&self, last: Edition) -> Cut {
        self.cut_everything(|_| last.next())
    }

    fn cut_everything(&self, edition: impl Fn(Edition) -> Edition) -> Cut {
        let cut = self.change(|word, claimed, _| {
            Some(Word { written: claimed, edition: edition(word.edition), open: false, ..word })
        });
        cut.expect("the claimed end can always be cut at")
    }

    /// Cuts off everything from `first` on, or from where the output is if it has gone past that, or nothing if it has gone
    /// past `last` as well. What comes before plays on.
    pub fn cut_between(&self, first: u64, last: u64) -> Option<Cut> {
        self.change(|word, claimed, written| {
            let frame = first.max(claimed);
            (frame <= last && frame <= written).then(|| Word { written: frame, edition: word.edition.next(), ..word })
        })
    }

    /// Lets the output take from the tape.
    pub fn open(&self) {
        self.change(|word, _, _| Some(Word { open: true, ..word }));
    }

    /// Keeps the output from taking anything until the tape is opened again.
    pub fn close(&self) {
        self.change(|word, _, _| Some(Word { open: false, ..word }));
    }

    /// Puts `next` in place of the word it was given, along with the claimed and the written end it stands for, unless it
    /// declines. Says where the tape then ends.
    fn change(&self, next: impl Fn(Word, u64, u64) -> Option<Word>) -> Option<Cut> {
        // In this order, as in `ends`.
        let released = self.tape.released.load(Ordering::Acquire);
        let mut word = self.tape.word.load(Ordering::Acquire);
        loop {
            let now = Word::unpack(word);
            let claimed = widen(now.claimed, released);
            let next = next(now, claimed, claimed + now.unread() as u64)?;
            match self.tape.word.compare_exchange_weak(word, next.pack(), Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Cut { frame: widen(next.written, claimed), edition: next.edition }),
                Err(changed) => word = changed,
            }
        }
    }
}

/// The samples of the ring, shared without a lock. Who may touch which of them is decided by the word.
#[cfg(not(loom))]
mod cells {
    use std::cell::UnsafeCell;

    pub(super) struct Cells(Box<[UnsafeCell<f32>]>);

    // SAFETY: the samples are plain numbers, and every access goes through the two functions below, whose callers hold the
    // samples they name to themselves.
    unsafe impl Sync for Cells {}

    impl Cells {
        pub fn new(len: usize) -> Self {
            Self((0..len).map(|_| UnsafeCell::new(0.0)).collect())
        }

        pub fn len(&self) -> usize {
            self.0.len()
        }

        /// # Safety
        ///
        /// No one else may read or write the samples from `at` on, `samples.len()` of them, during the call.
        pub unsafe fn put(&self, at: usize, samples: &[f32]) {
            let cells = &self.0[at..at + samples.len()];
            // SAFETY: `UnsafeCell<f32>` is laid out as an `f32`, the slice above checked the bounds, and the caller vouches
            // for the exclusive access.
            unsafe {
                std::ptr::copy_nonoverlapping(samples.as_ptr(), UnsafeCell::raw_get(cells.as_ptr()), samples.len())
            }
        }

        /// # Safety
        ///
        /// No one may write the samples from `at` on, `out.len()` of them, during the call.
        pub unsafe fn get(&self, at: usize, out: &mut [f32]) {
            let cells = &self.0[at..at + out.len()];
            // SAFETY: as in `put`.
            unsafe { std::ptr::copy_nonoverlapping(UnsafeCell::raw_get(cells.as_ptr()), out.as_mut_ptr(), out.len()) }
        }
    }
}

/// The same with every access under the model checker's eyes.
#[cfg(loom)]
mod cells {
    use loom::cell::UnsafeCell;

    pub(super) struct Cells(Box<[UnsafeCell<f32>]>);

    // SAFETY: loom reports any access that is not properly ordered.
    unsafe impl Sync for Cells {}

    impl Cells {
        pub fn new(len: usize) -> Self {
            Self((0..len).map(|_| UnsafeCell::new(0.0)).collect())
        }

        pub fn len(&self) -> usize {
            self.0.len()
        }

        pub unsafe fn put(&self, at: usize, samples: &[f32]) {
            for (cell, sample) in self.0[at..].iter().zip(samples) {
                cell.with_mut(|cell| unsafe { *cell = *sample });
            }
        }

        pub unsafe fn get(&self, at: usize, out: &mut [f32]) {
            for (cell, sample) in self.0[at..].iter().zip(out) {
                *sample = cell.with(|cell| unsafe { *cell });
            }
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    fn numbered(from: u64, count: usize) -> Vec<f32> {
        (from..from + count as u64).flat_map(|frame| [frame as f32, -(frame as f32)]).collect()
    }

    fn open_tape(channels: usize, frames: usize) -> (TapeWriter, TapeReader, TapeEditor) {
        let (writer, reader, editor) = tape(channels, frames);
        editor.open();
        (writer, reader, editor)
    }

    fn read(reader: &mut TapeReader, frames: usize) -> (Claim, Vec<f32>) {
        let mut out = vec![0.0; frames * 2];
        let claim = reader.read(&mut out);
        out.truncate(claim.frames * 2);
        (claim, out)
    }

    #[test]
    fn frames_come_out_as_they_went_in_across_the_seam_of_the_ring() {
        let (mut writer, mut reader, _) = open_tape(2, 8);
        let (mut next_in, mut next_out) = (0, 0);
        for round in 0..200_u64 {
            let count = (round % 7) as usize;
            let taken = writer.write(&numbered(next_in, count)).unwrap();
            next_in += taken as u64;
            let (claim, samples) = read(&mut reader, 5);
            assert_eq!(claim.from, next_out);
            assert_eq!(samples, numbered(next_out, claim.frames));
            next_out += claim.frames as u64;
        }
        assert!(next_out > 400);
    }

    #[test]
    fn a_full_tape_takes_only_what_fits() {
        let (mut writer, mut reader, _) = open_tape(2, 8);
        assert_eq!(writer.write(&numbered(0, 20)), Ok(8));
        assert_eq!(writer.write(&numbered(8, 1)), Ok(0));
        read(&mut reader, 3);
        assert_eq!(writer.write(&numbered(8, 20)), Ok(3));
        assert_eq!((writer.end(), writer.unread()), (11, 8));
    }

    #[test]
    fn a_cut_drops_what_is_not_taken_and_stops_the_writer_until_it_resumes() {
        let (mut writer, mut reader, editor) = open_tape(2, 8);
        writer.write(&numbered(0, 6)).unwrap();
        read(&mut reader, 2);

        let cut = editor.cut_unread();
        assert_eq!(cut.frame, 2);
        assert_eq!((editor.claimed(), editor.written()), (2, 2));
        assert_eq!(read(&mut reader, 8).0, Claim { from: 2, frames: 0 });
        assert_eq!(writer.write(&numbered(6, 1)), Err(WasCut));

        writer.resume(cut);
        writer.write(&numbered(100, 2)).unwrap();
        editor.open();
        assert_eq!(read(&mut reader, 8), (Claim { from: 2, frames: 2 }, numbered(100, 2)));
    }

    #[test]
    fn what_is_written_after_cutting_everything_waits_until_the_tape_is_opened() {
        let (mut writer, mut reader, editor) = open_tape(2, 8);
        writer.resume(editor.cut_unread());
        writer.write(&numbered(0, 3)).unwrap();
        assert_eq!(read(&mut reader, 8).0.frames, 0);
        editor.open();
        assert_eq!(read(&mut reader, 2).0.frames, 2);
        editor.close();
        assert_eq!(read(&mut reader, 8).0.frames, 0);
    }

    #[test]
    fn a_cut_that_changes_nothing_still_stops_the_writer() {
        let (mut writer, _reader, editor) = open_tape(2, 8);
        editor.cut_unread();
        assert_eq!(writer.write(&numbered(0, 1)), Err(WasCut));
    }

    #[test]
    fn a_cut_behind_the_reader_is_refused_and_leaves_the_tape_alone() {
        let (mut writer, mut reader, editor) = open_tape(2, 8);
        writer.write(&numbered(0, 8)).unwrap();
        read(&mut reader, 5);
        assert_eq!(editor.cut_between(4, 4), None);
        assert_eq!(writer.write(&[]), Ok(0), "a refused cut does not disturb the writer");
        writer.resume(editor.cut_between(6, 6).unwrap());
        assert_eq!(read(&mut reader, 8).0, Claim { from: 5, frames: 1 }, "what comes before a cut plays on");
        assert_eq!(editor.cut_between(7, 7), None, "nothing is written there any more");
    }

    #[test]
    fn a_cut_gives_way_to_the_reader_up_to_its_last_frame() {
        let (mut writer, mut reader, editor) = open_tape(2, 8);
        writer.write(&numbered(0, 8)).unwrap();
        read(&mut reader, 5);
        assert_eq!(editor.cut_between(2, 4), None);
        assert_eq!(editor.cut_between(2, 7).map(|cut| cut.frame), Some(5));
        assert_eq!(editor.written(), 5);
    }

    #[test]
    fn a_new_tape_has_no_edition_of_the_one_before() {
        let (mut old_writer, _, old) = open_tape(1, 8);
        let last = old.cut_unread();
        old_writer.resume(last);
        let (_, _, new) = tape(1, 8);
        assert_ne!(new.cut_after(last.edition).edition, old_writer.edition());
    }

    #[test]
    fn frame_numbers_outgrow_the_bits_the_word_keeps() {
        let (mut writer, mut reader, editor) = open_tape(1, 1 << 16);
        let silence = vec![0.0; 1 << 16];
        let mut out = silence.clone();
        for _ in 0..(3 << INDEX_BITS) / silence.len() {
            assert_eq!(writer.write(&silence), Ok(silence.len()));
            reader.read(&mut out);
        }
        assert_eq!(editor.claimed(), 3 << INDEX_BITS);
        writer.write(&[0.0; 10]).unwrap();
        assert_eq!(editor.written(), (3 << INDEX_BITS) + 10);
        let frame = (3 << INDEX_BITS) + 4;
        assert_eq!(editor.cut_between(frame, frame).map(|cut| cut.frame), Some(frame));
    }

    #[test]
    fn the_largest_tape_can_be_full() {
        let (mut writer, mut reader, editor) = open_tape(1, MAX_FRAMES);
        writer.write(&vec![0.0; MAX_FRAMES]).unwrap();
        assert_eq!((editor.claimed(), editor.written()), (0, MAX_FRAMES as u64));
        let end = MAX_FRAMES as u64;
        assert_eq!(editor.cut_between(end, end).map(|cut| cut.frame), Some(end));
        reader.read(&mut vec![0.0; MAX_FRAMES]);
        assert_eq!(editor.cut_unread().frame, end);
    }

    #[test]
    fn a_number_is_widened_to_the_first_one_from_there() {
        let past = 5 << INDEX_BITS;
        assert_eq!(widen(3, past), past + 3);
        assert_eq!(widen(3, past + 3), past + 3);
        assert_eq!(widen(2, past + 3), past + INDEX_MASK + 3);
        assert_eq!(widen(MAX_FRAMES as u64, past), past + MAX_FRAMES as u64);
    }
}

/// Every interleaving of the three parties on a small tape, tried by the model checker:
/// `RUSTFLAGS="--cfg loom" cargo test -p drive-player-engine --release --lib model`.
#[cfg(all(test, loom))]
mod model {
    use super::*;
    use loom::thread;

    fn open_tape(channels: usize, frames: usize) -> (TapeWriter, TapeReader, TapeEditor) {
        let (writer, reader, editor) = tape(channels, frames);
        editor.open();
        (writer, reader, editor)
    }

    /// The reader against the writer, with the ring wrapping: nothing is lost, repeated or torn.
    #[test]
    fn reading_while_writing() {
        loom::model(|| {
            let (mut writer, mut reader, _) = open_tape(1, 2);
            let writing = thread::spawn(move || {
                let mut next = 1.0;
                for _ in 0..3 {
                    if writer.write(&[next]) == Ok(1) {
                        next += 1.0;
                    }
                }
            });
            let mut expected = 1.0;
            for _ in 0..3 {
                let mut out = [0.0];
                if reader.read(&mut out).frames == 1 {
                    assert_eq!(out[0], expected);
                    expected += 1.0;
                }
            }
            writing.join().unwrap();
        });
    }

    /// The reader against a cut: either the cut is refused and the reader plays on, or it is granted and not one of the
    /// frames behind it is ever heard.
    #[test]
    fn cutting_while_reading() {
        loom::model(|| {
            let (mut writer, mut reader, editor) = open_tape(1, 4);
            writer.write(&[1.0, 2.0]).unwrap();
            let cutting = thread::spawn(move || {
                let cut = editor.cut_between(1, 1);
                if let Some(cut) = cut {
                    writer.resume(cut);
                    writer.write(&[3.0]).unwrap();
                }
                cut.is_some()
            });
            let mut heard = Vec::new();
            for _ in 0..2 {
                let mut out = [0.0; 2];
                let claim = reader.read(&mut out);
                heard.extend_from_slice(&out[..claim.frames]);
            }
            let granted = cutting.join().unwrap();
            let mut out = [0.0; 2];
            let claim = reader.read(&mut out);
            heard.extend_from_slice(&out[..claim.frames]);
            assert_eq!(heard, if granted { [1.0, 3.0] } else { [1.0, 2.0] });
        });
    }

    /// The reader against a cut that gives way to it: what was taken is heard as it was, and everything from there on anew.
    #[test]
    fn cutting_wherever_the_reader_is() {
        loom::model(|| {
            let (mut writer, mut reader, editor) = open_tape(1, 4);
            writer.write(&[0.0, 1.0, 2.0]).unwrap();
            let cutting = thread::spawn(move || {
                let cut = editor.cut_between(1, 3).unwrap();
                writer.resume(cut);
                let anew: Vec<f32> = (cut.frame..4).map(|frame| 10.0 + frame as f32).collect();
                writer.write(&anew).unwrap();
                cut.frame as usize
            });
            let mut heard = Vec::new();
            let mut read = |reader: &mut TapeReader| {
                let mut out = [0.0; 2];
                let claim = reader.read(&mut out);
                heard.extend_from_slice(&out[..claim.frames]);
            };
            read(&mut reader);
            read(&mut reader);
            let cut = cutting.join().unwrap();
            read(&mut reader);
            read(&mut reader);
            assert!((1..=3).contains(&cut));
            assert_eq!(heard[..cut], [0.0, 1.0, 2.0][..cut]);
            assert_eq!(heard[cut..], [10.0, 11.0, 12.0, 13.0][cut..]);
        });
    }

    /// The writer against a cut: whatever it was writing either lands before the cut, and is cut off, or is refused.
    #[test]
    fn cutting_while_writing() {
        loom::model(|| {
            let (mut writer, mut reader, editor) = open_tape(1, 4);
            let writing = thread::spawn(move || {
                let outcome = writer.write(&[1.0]);
                (writer, outcome)
            });
            let cut = editor.cut_unread();
            let (mut writer, _) = writing.join().unwrap();
            assert_eq!(writer.write(&[2.0]), Err(WasCut));
            writer.resume(cut);
            writer.write(&[9.0]).unwrap();
            editor.open();
            let mut out = [0.0; 4];
            let claim = reader.read(&mut out);
            assert_eq!((claim.frames, out[0]), (1, 9.0));
        });
    }

    /// All three at once, on a seek: nothing that was written after the cut is taken before the tape is opened for it, and
    /// then it is taken whole. Three threads have too many interleavings to try them all, so this tries those in which a
    /// thread is interrupted at most twice; that is where nearly every such mistake shows.
    #[test]
    fn seeking_while_writing_and_reading() {
        let mut model = loom::model::Builder::new();
        model.preemption_bound = Some(2);
        model.check(|| {
            let (mut writer, mut reader, editor) = open_tape(1, 4);
            writer.write(&[1.0]).unwrap();
            let (order, orders) = loom::sync::mpsc::channel::<Cut>();
            let recording = thread::spawn(move || {
                let _ = writer.write(&[2.0]);
                writer.resume(orders.recv().unwrap());
                writer.write(&[8.0]).unwrap();
            });
            let seeking = thread::spawn(move || {
                order.send(editor.cut_unread()).unwrap();
                editor
            });
            let mut out = [0.0; 4];
            let before = reader.read(&mut out).frames;
            assert!(out[..before].iter().zip([1.0, 2.0]).all(|(heard, old)| *heard == old));
            recording.join().unwrap();
            let editor = seeking.join().unwrap();
            assert_eq!(reader.read(&mut out).frames, 0);
            editor.open();
            assert_eq!((reader.read(&mut out).frames, out[0]), (1, 8.0));
        });
    }
}

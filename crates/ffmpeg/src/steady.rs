//! Media in which all packets have the same size.
//!
//! A format without a container says nowhere where a moment is. But where every packet is as large as the others, the place of each
//! follows from its number, and nothing in between has to be read.
//!
//! Whether that is so, nobody can tell for certain who has not read all of it. What can be seen is that the first packets are of
//! one size, and that packets far from there begin where they should. Had some on the way another size, those that follow would be
//! somewhere else, unless the differences happen to add up to whole packets.

use std::{iter, ops::Range, slice};

use drive_player_engine::MediaError;
use ffmpeg_sys::*;

use crate::input::Input;

/// How much of the beginning is looked at. That is a second or more of most media.
const OPENING: u64 = 32 * 1024;

/// How many packets in a row have to be where they should, to tell them from bytes that only look like one.
const FEW: u64 = 4;

/// By how many packets what a media states can be fewer than it has: an encoder's delay and padding are not counted.
const UNCOUNTED: u64 = 4;

/// The largest packet of an MP3 file, one of which can hold a tag right before the first one with sound.
const LONGEST_TAG: u64 = 1_441;

/// The longest beginning of a packet that is compared.
const LONGEST_MASK: usize = 5;

/// Packets of one size that follow each other from some place on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Steady {
    place: u64,
    /// So many bytes are in so many packets. What is stated is the bit rate, and a packet does not always have a whole number of
    /// bytes at that. Then some have more than others, so that none is ever far from where it would be.
    bytes: u64,
    packets: u64,
    /// How far that is at most.
    padding: u64,
    /// How the first packet begins, and which bits of that state the size: all others have those too.
    begin: [u8; LONGEST_MASK],
    mask: &'static [u8],
    timestamp: i64,
    /// What timestamps count.
    unit: AVRational,
    /// Frames in a packet, and in a second.
    frames: i64,
    sample_rate: i32,
    /// Whether packets far from the beginning were seen to be where they should be.
    is_confirmed: bool,
}

/// The bits in the beginning of a packet that state its size and how long it is, without one for the padding, and how many bytes that
/// is. `None` for a codec that gives every packet the size it needs, or is not known to do anything else.
fn size_bits(codec: &str) -> Option<(&'static [u8], u64)> {
    Some(match codec {
        // The layer, the bit rate, and the sample rate.
        "mp2" | "mp3" => (&[0xff, 0xfe, 0xfc], 1),
        // The sample rate and the bit rate, after a checksum.
        "ac3" => (&[0xff, 0xff, 0, 0, 0xfe], 2),
        // The size itself, the sample rate, and the number of blocks.
        "eac3" => (&[0xff, 0xff, 0xff, 0xff, 0xf0], 0),
        // The bit rate. Silence can have another one.
        "amr_nb" | "amr_wb" => (&[0xfb], 0),
        _ => return None,
    })
}

/// Whether the packet that ends with `bytes` holds a tag saying that others are of any size. Encoders give it one name for those, and
/// another one if all are of one size.
fn says_they_differ(bytes: &[u8]) -> bool {
    // By the version and the number of channels it is this far from where the packet begins, or always the same for the other kind.
    let places: [(&[u8], &[usize]); 2] = [(b"Xing", &[36, 21, 13]), (b"VBRI", &[36])];
    places.iter().any(|(name, distances)| {
        let begins = |place: usize| matches!(bytes.get(place..), Some([0xff, second, ..]) if second & 0xe0 == 0xe0);
        let mut tags = bytes.windows(4).enumerate().filter(|(_, tag)| tag == name);
        tags.any(|(place, _)| distances.iter().any(|distance| place.checked_sub(*distance).is_some_and(begins)))
    })
}

impl Steady {
    /// Looks at the beginning of `input`, of which the `first` packet was just read, for whether its packets seem to be of one size.
    /// Nothing that FFmpeg has not read already is read for it, as far as possible.
    pub fn measure(input: &mut Input, first: &AVPacket) -> Result<Option<Self>, MediaError> {
        // Where the demuxer has a way of its own to find places, it does not have to be told.
        if !input.has_generic_index() || first.pts == AV_NOPTS_VALUE || first.data.is_null() {
            return Ok(None);
        }
        let (Some((mask, padding)), Ok(place)) = (size_bits(&input.codec()), u64::try_from(first.pos)) else {
            return Ok(None);
        };
        if says_they_differ(&input.kept_before(place, LONGEST_TAG).1) {
            return Ok(None);
        }
        // SAFETY: an open stream has codec parameters.
        let parameters = unsafe { &*input.stream().codecpar };
        let (unit, sample_rate, bit_rate) = (input.stream().time_base, parameters.sample_rate, parameters.bit_rate);
        if sample_rate <= 0 {
            return Ok(None);
        }
        // SAFETY: plain arithmetic on valid fractions: an open stream has a unit for its timestamps.
        let frames = unsafe { av_rescale_q(first.duration, unit, AVRational { num: 1, den: sample_rate }) };
        let mut begin = [0; LONGEST_MASK];
        // SAFETY: a packet that was read holds so many bytes.
        let first_bytes = unsafe { slice::from_raw_parts(first.data, first.size as usize) };
        let Some(compared) = first_bytes.get(..mask.len()).filter(|_| frames > 0) else { return Ok(None) };
        begin[..mask.len()].copy_from_slice(compared);

        let opening = input.look_at(place..place + OPENING)?;
        let steady = |(bytes, packets, padding)| Self {
            place,
            bytes,
            packets,
            padding,
            begin,
            mask,
            timestamp: first.pts,
            unit,
            frames,
            sample_rate,
            is_confirmed: false,
        };
        // As large as the first one, or as large as the bit rate says.
        let as_stated = (bit_rate.max(0) as u64 * frames as u64, 8 * sample_rate as u64, padding);
        let sizes =
            [(first_bytes.len() as u64, 1, 0), as_stated].into_iter().filter(|(bytes, packets, _)| bytes > packets);
        Ok(sizes.map(steady).find(|steady| {
            let is_enough = steady.stretch(0).end <= place + opening.len() as u64;
            is_enough && steady.find(0, place, &opening).is_some() && steady.is_as_long_as_stated(input)
        }))
    }

    /// Whether as many packets as the media states it has, if it does, would be about as large as the file is. There can be
    /// something else at the end, such as tags with a picture.
    fn is_as_long_as_stated(&self, input: &Input) -> bool {
        let all = self.count(input.size());
        self.stated(input).is_none_or(|stated| (all - all / 8..=all + 1).contains(&stated))
    }

    /// How many packets the media states it has.
    fn stated(&self, input: &Input) -> Option<u64> {
        let is_stated = input.format().duration_estimation_method == AVFMT_DURATION_FROM_STREAM;
        (is_stated && input.stream().duration > 0).then(|| self.number(self.timestamp + input.stream().duration))
    }

    /// Tells `input` where the packet at `timestamp` is, for FFmpeg not to read all that comes before when it is sent there next. Gives
    /// itself back, unless the packets turn out not to be of one size.
    pub fn point_out(mut self, input: &mut Input, timestamp: i64) -> Result<Option<Self>, MediaError> {
        let number = self.number(timestamp);
        if input.is_near(self.stretch(number).start, timestamp) {
            return Ok(Some(self));
        }
        let stated = self.stated(input);
        let checks = match stated {
            Some(stated) => vec![stated * 99 / 100],
            None => (1..4).map(|quarter| self.count(input.size()) * quarter / 4).collect(),
        };
        if !self.is_confirmed {
            for check in &checks {
                if self.look_for(*check, input)?.is_none() {
                    return Ok(None);
                }
            }
            // A media that ends where as many packets do as it says has none of another size. If it goes on, some were larger.
            if let Some(stated) = stated
                && self.look_for(stated + UNCOUNTED, input)?.is_some()
            {
                return Ok(None);
            }
            self.is_confirmed = true;
        }
        // The sound may end before the file does, or a part of it may be damaged. Any place before that will do as well, and only
        // costs the reading from there on.
        let before = checks.into_iter().rev().filter(|check| *check < number);
        for number in iter::once(number).chain(before) {
            if let Some(place) = self.look_for(number, input)? {
                input.add_place(place as i64, self.timestamp(number));
                break;
            }
        }
        Ok(Some(self))
    }

    /// Where the packet with a number is, if it is where it should be.
    fn look_for(&self, number: u64, input: &mut Input) -> Result<Option<u64>, MediaError> {
        let stretch = self.stretch(number);
        let start = stretch.start;
        Ok(self.find(number, start, &input.turn_to(stretch)?))
    }

    /// Where the packet with a number should be.
    fn expected(&self, number: u64) -> u64 {
        self.place + (u128::from(number) * u128::from(self.bytes) / u128::from(self.packets)) as u64
    }

    /// How many whole packets there can be before a place.
    fn count(&self, place: u64) -> u64 {
        (u128::from(place.saturating_sub(self.place)) * u128::from(self.packets) / u128::from(self.bytes)) as u64
    }

    /// The number of the packet that is played at `timestamp`.
    fn number(&self, timestamp: i64) -> u64 {
        let time = i128::from(timestamp) - i128::from(self.timestamp);
        let frame = time * i128::from(self.unit.num) * i128::from(self.sample_rate) / i128::from(self.unit.den);
        (frame.max(0) / i128::from(self.frames)) as u64
    }

    /// When the packet with a number is played.
    fn timestamp(&self, number: u64) -> i64 {
        let second = AVRational { num: 1, den: self.sample_rate };
        // SAFETY: plain arithmetic on valid fractions.
        self.timestamp + unsafe { av_rescale_q(number as i64 * self.frames, second, self.unit) }
    }

    /// Where to look for the packet with a number, and a few after it.
    fn stretch(&self, number: u64) -> Range<u64> {
        let end = self.expected(number + FEW - 1) + self.padding + self.mask.len() as u64;
        self.expected(number).saturating_sub(self.padding)..end
    }

    /// Where the packet with a number begins, if it and all others in `bytes`, which are those from the place `start` on, are where
    /// they should be.
    fn find(&self, number: u64, start: u64, bytes: &[u8]) -> Option<u64> {
        let end = start + bytes.len() as u64;
        let place = self.begin_near(self.expected(number), start, bytes)?;
        let others = (number + 1..).map(|number| self.expected(number));
        let mut others = others.take_while(|place| place + self.padding + self.mask.len() as u64 <= end);
        others.all(|place| self.begin_near(place, start, bytes).is_some()).then_some(place)
    }

    /// Where a packet begins that is `expected` at a place, but for the padding of those before.
    fn begin_near(&self, expected: u64, start: u64, bytes: &[u8]) -> Option<u64> {
        (expected.saturating_sub(self.padding).max(start)..=expected + self.padding).find(|place| {
            let here = bytes.get((place - start) as usize..).and_then(|bytes| bytes.get(..self.mask.len()));
            here.is_some_and(|here| {
                here.iter().zip(&self.begin).zip(self.mask).all(|((byte, first), mask)| (byte ^ first) & mask == 0)
            })
        })
    }
}

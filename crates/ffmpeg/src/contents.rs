//! The table of contents of an MP3 file.
//!
//! An encoder that gives every packet the size it needs usually puts a tag in front of them ("Xing"), which also says where each
//! hundredth of them begins. That is only about right, and the only thing in such a file that says anything about it.

/// How many entries the table has, and into how many parts of the file they point.
const ENTRIES: usize = 100;
const PARTS: u64 = 256;

/// The packets that the table was made from are a few hundred at regular distances, of which there are at least this many.
const SAMPLES: u64 = 200;

/// How much there can be between the beginning of the tag and the first packet: the rest of the largest packet there is.
pub(crate) const LONGEST_TAG: u64 = 1_441;

/// How far into its packet the tag begins at most.
const LATEST_TAG: u64 = 36;

/// The bytes in which [`find_packet`] finds one.
pub(crate) const ENOUGH_FOR_A_PACKET: u64 = (IN_A_ROW as u64 + 1) * 1_441 + 4;

/// How many packets have to follow each other to tell them from bytes that only look like one.
const IN_A_ROW: usize = 3;

/// The bit rates of layer III in kilobits per second, by what a packet states, for the sample rates of MPEG-1 and the lower ones.
const BIT_RATES: [[usize; 16]; 2] = [
    [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0],
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0],
];

#[derive(Clone, Debug)]
pub(crate) struct Contents {
    /// Where the part of the file begins that the table is about.
    place: u64,
    /// How many bytes that has, and how many packets.
    bytes: u64,
    packets: u64,
    /// In which of its parts each hundredth of the packets begins.
    entries: [u8; ENTRIES],
}

impl Contents {
    /// The table in the tag that is somewhere in `bytes`, which are those before the first packet, from `start` on.
    pub fn find(bytes: &[u8], start: u64) -> Option<Self> {
        let tag = bytes.windows(4).rposition(|name| name == b"Xing" || name == b"Info")?;
        let fields = &bytes[tag + 4..];
        let number = |at: usize| Some(u32::from_be_bytes(fields.get(at..at + 4)?.try_into().ok()?));
        // Which of the fields there are. All of these have to be.
        if number(0)? & 0b111 != 0b111 {
            return None;
        }
        let (packets, size) = (number(4)?.into(), number(8)?.into());
        let entries: [u8; ENTRIES] = fields.get(12..12 + ENTRIES)?.try_into().ok()?;
        let is_in_order = entries.is_sorted() && entries[0] < entries[ENTRIES - 1];
        // The packet with the tag begins a few bytes before that, which makes no difference here.
        (is_in_order && packets > 0 && size > 0).then_some(Self {
            place: start + tag as u64,
            bytes: size,
            packets,
            entries,
        })
    }

    /// Whether all that the table is about is in a file of `size` bytes, and none of it was cut off.
    pub fn is_within(&self, size: u64) -> bool {
        self.place + self.bytes <= size + LATEST_TAG
    }

    /// How many packets there are.
    pub fn packets(&self) -> u64 {
        self.packets
    }

    /// The last packet before or at `packet` that the table says something about, and about where that is. `None` close to the
    /// beginning.
    pub fn before(&self, packet: u64) -> Option<(u64, u64)> {
        // Of a very short media the first entries are all about the first packet, which is where the media begins.
        let entry =
            (1..ENTRIES).rev().find(|entry| self.packet(*entry) <= packet).filter(|entry| self.packet(*entry) > 0)?;
        // What is stated is the part of the file, and the middle of that is right in most cases.
        let place = (2 * u64::from(self.entries[entry]) + 1) * self.bytes / (2 * PARTS);
        Some((self.packet(entry), self.place + place))
    }

    /// How many packets there are from one entry to the next.
    pub fn packets_between_entries(&self) -> u64 {
        self.packets / ENTRIES as u64
    }

    /// The packet an entry is about.
    fn packet(&self, entry: usize) -> u64 {
        self.packets * entry as u64 / ENTRIES as u64
    }

    /// How many packets there can be at most between where a packet is and where the table says it is.
    pub fn error(&self) -> u64 {
        let differs = |entry: usize| move |other: &usize| self.entries.get(*other) != Some(&self.entries[entry]);
        // It is in the same part of the file as the entry says. So it comes after any packet of a part before that, and before any
        // of a part after it. Where there is silence, many packets are in one part.
        let longest = (1..ENTRIES).map(|entry| {
            let before = (0..entry).rev().find(differs(entry)).unwrap_or(0);
            let after = (entry..=ENTRIES).find(differs(entry)).unwrap_or(ENTRIES);
            (entry - before).max(after - entry) as u64
        });
        let hundredths = longest.max().unwrap_or(ENTRIES as u64);
        (hundredths * self.packets).div_ceil(ENTRIES as u64) + self.packets.div_ceil(SAMPLES) + 1
    }
}

/// Where in `bytes` a packet begins that is of the same kind as one that begins with `first`, and has `frames`.
pub(crate) fn find_packet(bytes: &[u8], first: &[u8], frames: i64, sample_rate: u32) -> Option<usize> {
    // The layer and the sample rate are the same in all of them, and the bit rate is not.
    let is_alike =
        |here: &[u8]| here[0] == first[0] && (here[1] ^ first[1]) & 0xfe == 0 && (here[2] ^ first[2]) & 0x0c == 0;
    let next = |at: usize| {
        let here = bytes.get(at..at + 4).filter(|here| is_alike(here))?;
        let bit_rate = BIT_RATES[usize::from(frames < 1_152)][usize::from(here[2] >> 4)];
        let size = frames as usize / 8 * bit_rate * 1_000 / sample_rate as usize + usize::from(here[2] >> 1 & 1);
        (bit_rate > 0).then_some(at + size)
    };
    (0..bytes.len()).find(|at| (0..IN_A_ROW).try_fold(*at, |at, _| next(at)).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table about `packets` in 256 kB, with the entries that `part` says.
    fn contents(packets: u32, part: impl Fn(usize) -> u8) -> Contents {
        let entries: Vec<u8> = (0..ENTRIES).map(part).collect();
        let fields = [&7_u32.to_be_bytes()[..], &packets.to_be_bytes(), &256_000_u32.to_be_bytes(), &entries].concat();
        Contents::find(&[&[0; 36][..], b"Xing", &fields, &[0; 50]].concat(), 1_000).unwrap()
    }

    #[test]
    fn an_entry_is_about_the_middle_of_what_it_can_mean() {
        let contents = contents(5_000, |entry| (entry * 2) as u8);
        assert_eq!(contents.packets(), 5_000);
        // Entry 30 is about packet 1500, and says that this is in part 60 of 256.
        for packet in [1_500, 1_549] {
            assert_eq!(contents.before(packet), Some((1_500, 1_036 + 60_500)));
        }
        assert_eq!(contents.before(5_000), Some((4_950, 1_036 + 198_500)));
        assert_eq!((contents.before(50).unwrap().0, contents.before(49)), (50, None));
    }

    #[test]
    fn the_error_is_as_large_as_where_the_table_says_least() {
        // Of 5000 packets, 50 are in a hundredth, and 25 from one sample to the next.
        assert_eq!(contents(5_000, |entry| (entry * 2) as u8).error(), 50 + 25 + 1);
        // Here 20 of the entries say the same, and the first and the last of them are that far from any others.
        let silent = |entry: usize| if (30..50).contains(&entry) { 60 } else { (entry * 2) as u8 };
        assert_eq!(contents(5_000, silent).error(), 20 * 50 + 25 + 1);
        // The same at the end, where nothing comes after it.
        assert_eq!(contents(5_000, |entry| entry.min(70) as u8).error(), 30 * 50 + 25 + 1);
    }

    /// A packet of MPEG-1 at 44.1 kHz with 128 kbit/s, or what begins like one.
    fn packet(header: [u8; 4], size: usize) -> Vec<u8> {
        let mut packet = vec![0; size];
        packet[..4].copy_from_slice(&header);
        packet
    }

    #[test]
    fn a_packet_is_found_where_others_follow_it() {
        let first = [0xff, 0xfb, 0xd0, 0x44];
        let plain = packet([0xff, 0xfb, 0x90, 0x44], 417);
        let padded = packet([0xff, 0xfa, 0x92, 0x04], 418);
        let find = |bytes: &[&[u8]]| find_packet(&bytes.concat(), &first, 1_152, 44_100);
        for packets in [[&plain, &plain, &plain], [&padded, &padded, &padded], [&plain, &padded, &plain]] {
            let packets = packets.map(Vec::as_slice).concat();
            assert_eq!(find(&[&[7; 50], &packets]), Some(50));
            // What begins like a packet of another rate, or like one that is not followed by any.
            for other in [packet([0xff, 0xfb, 0x94, 0x44], 417).repeat(3), plain[..100].to_vec(), plain[..3].to_vec()] {
                assert_eq!(find(&[&other, &packets]), Some(other.len()));
            }
            // Two are not enough.
            assert_eq!(find(&[&packets[..800]]), None);
        }
        // Of another layer.
        assert_eq!(find(&[&packet([0xff, 0xfd, 0x90, 0x44], 417).repeat(4)]), None);
        // With half the sample rate there are half as many frames in one.
        let low = packet([0xff, 0xf3, 0x80, 0x44], 208).repeat(3);
        assert_eq!(find_packet(&low, &[0xff, 0xf3, 0x40, 0x44], 576, 22_050), Some(0));
    }
}

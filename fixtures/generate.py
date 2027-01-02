#!/usr/bin/env python3
"""Writes the media the format tests play: one known signal, cut in two, in every format.

    fixtures/generate.py

The signal is a formula (`signal` below), which the tests compute for themselves (crates/ffmpeg/tests/common/mod.rs): so
there is no reference file, and every decoded frame can be checked for its value and its place. It is cut at a frame that
falls on no codec's block boundary. Playing the two halves one after the other has to give the uncut signal back.

Needs an `ffmpeg` program with libmp3lame, libvorbis, libopus, libopencore-amrnb and libvo-amrwbenc, and `mkvmerge`. They
only write the test media; nothing of them becomes part of the engine.
"""

import math
import pathlib
import struct
import subprocess
import tempfile
from typing import NamedTuple

HERE = pathlib.Path(__file__).resolve().parent
TAU = 2 * math.pi

# Where the halves begin and end, in frames at the rates that codecs know. What is only one file is the first half. Those for
# speech are longer than the time their decoders are given to settle.
CUTS = {
    8_000: (0, 96_011, None),
    16_000: (0, 192_011, None),
    44_100: (0, 30_011, 52_233),
    48_000: (0, 32_687, 56_901),
    96_000: (0, 60_011, None),
}


class Format(NamedTuple):
    # The file's, without the half and the extension.
    name: str
    extension: str
    rate: int
    # How close the samples must be: see `Accuracy` in crates/ffmpeg/tests/common/mod.rs.
    accuracy: str
    arguments: list[str]
    channels: int = 2
    # How many frames that were not in the signal are played before and after it. There are none where the file tells what
    # its encoder added. What is missing at the end counts as less than none.
    lead: int = 0
    tail: int = 0
    # Whether the file states its length to the frame.
    length: str = "exact"


def signal(rate, frame, channels):
    """Left: a chirp from 300 Hz upwards over a low tone. Right: two steady tones, one of them swelling. Mono is the mean."""
    t = frame / rate
    left = 0.4 * math.sin(TAU * (300 * t + 1_500 * t * t)) + 0.2 * math.sin(TAU * 110 * t)
    right = 0.3 * math.sin(TAU * 440 * t) * (1 - 0.5 * math.cos(TAU * 3 * t)) + 0.1 * math.sin(TAU * 3_000 * t)
    return (left, right) if channels == 2 else ((left + right) / 2,)


def encode(output, format, start, end):
    """Writes the frames from `start` to before `end` to the file `output`, or returns what it would hold if that is "-"."""
    samples = b"".join(
        struct.pack(f"<{format.channels}f", *signal(format.rate, frame, format.channels)) for frame in range(start, end)
    )
    command = ["ffmpeg", "-v", "error", "-y", "-f", "f32le", "-ar", str(format.rate), "-ac", str(format.channels), "-i", "-"]
    command += ["-map_metadata", "-1", "-fflags", "+bitexact", "-flags:a", "+bitexact", *format.arguments, str(output)]
    return subprocess.run(command, input=samples, stdout=subprocess.PIPE, check=True).stdout


AAC = ["-c:a", "aac", "-b:a", "160k"]
ALAC = ["-c:a", "alac", "-sample_fmt", "s16p"]
FLAC = ["-c:a", "flac", "-sample_fmt", "s16"]
MP3 = ["-c:a", "libmp3lame", "-b:a", "160k"]
OPUS = ["-c:a", "libopus", "-b:a", "128k"]
VORBIS = ["-c:a", "libvorbis", "-q:a", "6"]
AC3 = ["-c:a", "ac3", "-b:a", "192k"]
EAC3 = ["-c:a", "eac3", "-b:a", "192k"]
AMR_NB = ["-c:a", "libopencore_amrnb", "-b:a", "12.2k"]
AMR_WB = ["-c:a", "libvo_amrwbenc", "-b:a", "23.85k"]

# Pages and clusters of a tenth of a second instead of one and of five, so that a seek has some to choose from.
OGG = ["-page_duration", "100000"]
MATROSKA = ["-cluster_time_limit", "100"]

HALVES = [
    Format("wav", "wav", 44_100, "exact", ["-c:a", "pcm_s16le"]),
    Format("flac", "flac", 44_100, "exact", FLAC),
    Format("alac", "m4a", 44_100, "exact", ALAC),
    Format("aac", "m4a", 44_100, "lossy", AAC),
    Format("mp3-vbr", "mp3", 44_100, "lossy", ["-c:a", "libmp3lame", "-q:a", "3"]),
    Format("mp3-cbr", "mp3", 44_100, "lossy", MP3),
    Format("vorbis", "ogg", 44_100, "lossy", [*VORBIS, *OGG]),
    Format("opus", "opus", 48_000, "lossy", [*OPUS, *OGG]),
    Format("ogg-flac", "oga", 44_100, "exact", [*FLAC, *OGG]),
    Format("caf-aac", "caf", 44_100, "lossy", [*AAC, "-f", "adts"]),
    Format("mka-flac", "mka", 44_100, "exact", [*FLAC, *MATROSKA], length="estimated"),
    Format("webm-opus", "webm", 48_000, "lossy", [*OPUS, *MATROSKA], length="estimated"),
]

# Ogg files have pages of a second each, and what a demuxer makes of a seek depends on those.
LONG = [
    Format("vorbis", "ogg", 44_100, "lossy", VORBIS),
    Format("opus", "opus", 48_000, "lossy", OPUS),
    Format("ogg-flac", "oga", 44_100, "exact", FLAC),
    # mkvmerge puts several packets together, of which only the first has a timestamp, and counts other than FFmpeg does.
    Format("mkvmerge-vorbis", "mka", 44_100, "lossy", [*VORBIS, "-f", "ogg"], 2, 0, 94, "estimated"),
]
LONG_SECONDS = 4

# These need no second half: what makes them different has nothing to do with how they begin and end.
SINGLES = [
    # Encoded with other settings than the other files of their kind, as a recording behind those in the same file may be.
    Format("vorbis-low", "ogg", 44_100, "lossy", ["-c:a", "libvorbis", "-q:a", "1", *OGG]),
    Format(
        "ogg-flac-s24",
        "oga",
        44_100,
        "exact",
        ["-c:a", "flac", "-sample_fmt", "s32", "-bits_per_raw_sample", "24", *OGG],
    ),
    Format("caf-alac", "caf", 44_100, "exact", ALAC),
    Format("caf-opus", "caf", 48_000, "lossy", [*OPUS, "-f", "opus"]),
    Format("mka-aac", "mka", 44_100, "lossy", [*AAC, *MATROSKA], length="estimated"),
    # At this rate its blocks can begin closer to each other than the milliseconds that Matroska counts in.
    Format("mka-vorbis", "mka", 96_000, "lossy", [*VORBIS, *MATROSKA], length="estimated"),
    # Of two streams the first one is played, and the other one is longer.
    Format(
        "mka-two",
        "mka",
        44_100,
        "exact",
        ["-map", "0:a", "-map", "0:a", "-frames:a:0", "5", *FLAC, *MATROSKA],
        tail=5 * 4_096 - 30_011,
        length="estimated",
    ),
    # Here the first one begins twelve seconds after the other.
    Format(
        "mka-late",
        "mka",
        44_100,
        "exact",
        ["-map", "0:a", "-map", "0:a", "-filter:a:0", "asetpts=PTS+12/TB", "-frames:a:0", "5", *FLAC, *MATROSKA],
        tail=5 * 4_096 - 30_011,
        length="estimated",
    ),
    Format("mka-ac3", "mka", 44_100, "lossy", [*AC3, *MATROSKA], length="estimated"),
    # At this rate its blocks are shorter than a millisecond.
    Format(
        "mka-truehd",
        "mka",
        44_100,
        "exact",
        ["-c:a", "truehd", "-sample_fmt", "s16p", "-strict", "-2", *MATROSKA],
        length="estimated",
    ),
    Format("mp4-eac3", "mp4", 48_000, "lossy", EAC3),
    Format("mp4-opus", "mp4", 48_000, "lossy", OPUS),
    Format(
        "fmp4-flac",
        "mp4",
        44_100,
        "exact",
        [*FLAC, "-movflags", "empty_moov+default_base_moof", "-frag_duration", "200000"],
    ),
    Format("wav-ima", "wav", 44_100, "lossy", ["-c:a", "adpcm_ima_wav"]),
    # Nothing in these says what the encoder added. They are padded to the end of their last block.
    Format("bare", "mp3", 44_100, "lossy", [*MP3, "-write_xing", "0", "-id3v2_version", "0"], 2, 1_105, 1_140, "estimated"),
    Format("bare", "mp2", 44_100, "lossy", ["-c:a", "mp2", "-b:a", "256k"], 2, 481, 612, "estimated"),
    Format("bare", "aac", 44_100, "noisy", AAC, 2, 1_024, 709, "estimated"),
    Format("bare", "ac3", 48_000, "lossy", AC3, 2, 256, 849, "estimated"),
    Format("bare", "eac3", 48_000, "lossy", EAC3, 2, 256, 849, "estimated"),
    Format("bare", "amr", 8_000, "speech", AMR_NB, 1, 40, 109, "estimated"),
    Format("bare", "awb", 16_000, "speech", [*AMR_WB, "-f", "amr"], 1, 95, 214, "estimated"),
    # These state their length, and still not what of it the encoder added: as recordings of telephones do, and as FFmpeg's
    # encoder for DTS does, which also leaves the last frames out.
    Format("amr", "3gp", 8_000, "speech", [*AMR_NB, "-use_editlist", "0"], 1, 40, 10),
    Format("dts", "mp4", 48_000, "lossy", ["-c:a", "dca", "-b:a", "768k", "-strict", "-2"], 2, 512, -512),
]

# So short that nothing can be learned from how its blocks follow each other.
SHORT = [Format("mka-aac-short", "mka", 44_100, "lossy", AAC, length="estimated")]
SHORT_FRAMES = 1_501

# Encodings of single samples, which share everything else with those above.
SAMPLES = [
    Format("wav-u8", "wav", 44_100, "coarse", ["-c:a", "pcm_u8"]),
    Format("wav-s24", "wav", 44_100, "exact", ["-c:a", "pcm_s24le"]),
    Format("wav-s32", "wav", 44_100, "exact", ["-c:a", "pcm_s32le"]),
    Format("wav-f32", "wav", 44_100, "exact", ["-c:a", "pcm_f32le"]),
    Format("wav-f64", "wav", 44_100, "exact", ["-c:a", "pcm_f64le"]),
    Format("wav-alaw", "wav", 44_100, "lossy", ["-c:a", "pcm_alaw"]),
    Format("wav-ulaw", "wav", 44_100, "lossy", ["-c:a", "pcm_mulaw"]),
    Format("aiff-s8", "aiff", 44_100, "coarse", ["-c:a", "pcm_s8"]),
    Format("aiff-s16", "aiff", 44_100, "exact", ["-c:a", "pcm_s16be"]),
    Format("aiff-s24", "aiff", 44_100, "exact", ["-c:a", "pcm_s24be"]),
    Format("aiff-s32", "aiff", 44_100, "exact", ["-c:a", "pcm_s32be"]),
    Format("aifc-sowt", "aifc", 44_100, "exact", ["-c:a", "pcm_s16le", "-f", "aiff"]),
    Format("aifc-f32", "aifc", 44_100, "exact", ["-c:a", "pcm_f32be", "-f", "aiff"]),
    Format("aifc-f64", "aifc", 44_100, "exact", ["-c:a", "pcm_f64be", "-f", "aiff"]),
    Format("aifc-alaw", "aifc", 44_100, "lossy", ["-c:a", "pcm_alaw", "-f", "aiff"]),
    Format("aifc-ulaw", "aifc", 44_100, "lossy", ["-c:a", "pcm_mulaw", "-f", "aiff"]),
    # AIFC counts the blocks of this one, and CAF the frames.
    Format("aifc-ima4", "aifc", 44_100, "noisy", ["-c:a", "adpcm_ima_qt", "-f", "aiff"], 2, 0, 53),
    Format("caf-ima4", "caf", 44_100, "noisy", ["-c:a", "adpcm_ima_qt"]),
    Format("caf-s16", "caf", 44_100, "exact", ["-c:a", "pcm_s16le"]),
    Format("caf-s24", "caf", 44_100, "exact", ["-c:a", "pcm_s24be"]),
    Format("caf-f32", "caf", 44_100, "exact", ["-c:a", "pcm_f32le"]),
    Format("mka-s16", "mka", 48_000, "exact", ["-af", "asetnsamples=n=256:p=0", "-c:a", "pcm_s16le"], length="estimated"),
    # It ends before its timestamps have shown how they are rounded.
    Format("mka-ac3-short", "mka", 44_100, "lossy", AC3, length="estimated"),
    # Two blocks each have the same timestamp.
    Format(
        "mka-s16-short",
        "mka",
        48_000,
        "exact",
        ["-af", "asetnsamples=n=32:p=0", "-c:a", "pcm_s16le", *MATROSKA],
        length="estimated",
    ),
]


def adts_packets(stream):
    """The packets of AAC in ADTS, without their headers."""
    packets = []
    while stream:
        length = int.from_bytes(stream[3:6], "big") >> 5 & 0x1FFF
        packets.append(stream[7:length])
        stream = stream[length:]
    return packets


def ogg_packets(stream):
    """The packets of Ogg, headers included."""
    packets, packet = [], b""
    while stream:
        lacing = stream[27 : 27 + stream[26]]
        stream = stream[27 + len(lacing) :]
        for length in lacing:
            packet += stream[:length]
            stream = stream[length:]
            if length < 255:
                packets.append(packet)
                packet = b""
    return packets


def caf(rate, codec, block, packets, cookie, delay, frames):
    """Packets in CAF as Apple's tools put them there. FFmpeg writes no packets there that are not all of the same length."""

    def chunk(kind, content):
        return kind + struct.pack(">q", len(content)) + content

    def number(value):
        digits = [value & 127]
        while value := value >> 7:
            digits.append(value & 127 | 128)
        return bytes(reversed(digits))

    description = struct.pack(">d4s5I", rate, codec, 0, 0, block, 2, 0)
    table = struct.pack(">qqii", len(packets), frames, delay, len(packets) * block - delay - frames)
    return b"".join([
        b"caff" + struct.pack(">HH", 1, 0),
        chunk(b"desc", description),
        chunk(b"kuki", cookie),
        chunk(b"pakt", table + b"".join(number(len(packet)) for packet in packets)),
        chunk(b"data", bytes(4) + b"".join(packets)),
    ])


def aac_in_caf(format, start, end):
    def descriptor(tag, content):
        return bytes([tag, 0x80, 0x80, 0x80, len(content)]) + content

    # MPEG-4's description of a stream: AAC-LC at 44.1 kHz in stereo, and its bit rate.
    specific = descriptor(5, bytes([0x12, 0x10]))
    config = descriptor(4, struct.pack(">BBxHII", 0x40, 0x15, 0x1800, 160_000, 160_000) + specific)
    cookie = descriptor(3, bytes(3) + config + descriptor(6, b"\2"))
    packets = adts_packets(encode("-", format, start, end))
    return caf(format.rate, b"aac ", 1_024, packets, cookie, 1_024, end - start)


def opus_in_caf(format, start, end):
    header, _, *packets = ogg_packets(encode("-", format, start, end))
    delay = int.from_bytes(header[10:12], "little")
    return caf(format.rate, b"opus", 960, packets, header, delay, end - start)


def mkvmerge(file, format, start, end):
    with tempfile.NamedTemporaryFile() as encoded:
        encode(encoded.name, format, start, end)
        command = ["mkvmerge", "--quiet", "--no-date", "--deterministic", "0", "--output", str(HERE / file)]
        # It states how long a stream is, and not when it ends as FFmpeg does, which only one that begins late can show.
        subprocess.run([*command, "--sync", "0:12000", encoded.name], check=True)


def write(file, format, start, end):
    """Writes one file, and returns its line of the manifest."""
    if format.name == "caf-aac":
        (HERE / file).write_bytes(aac_in_caf(format, start, end))
    elif format.name == "caf-opus":
        (HERE / file).write_bytes(opus_in_caf(format, start, end))
    elif format.name.startswith("mkvmerge"):
        mkvmerge(file, format, start, end)
    else:
        encode(HERE / file, format, start, end)
    frames, tail = end - start + min(format.tail, 0), max(format.tail, 0)
    columns = format.rate, format.channels, start, frames, format.lead, tail, format.length, format.accuracy
    return "  ".join(map(str, (file, *columns)))


def main():
    lines = ["# file  rate  channels  first frame  frames  lead  tail  length  accuracy"]
    for format in HALVES:
        start, cut, end = CUTS[format.rate]
        for half, first, last in (("a", start, cut), ("b", cut, end)):
            lines.append(write(f"{format.name}-{half}.{format.extension}", format, first, last))
    for format in LONG:
        lines.append(write(f"{format.name}-long.{format.extension}", format, 0, LONG_SECONDS * format.rate + 1_234))
    for format in SINGLES:
        start, cut, _ = CUTS[format.rate]
        lines.append(write(f"{format.name}.{format.extension}", format, start, cut))
    for format in SHORT:
        lines.append(write(f"{format.name}.{format.extension}", format, 0, SHORT_FRAMES))
    for format in SAMPLES:
        lines.append(write(f"{format.name}.{format.extension}", format, 0, 5_003))
    (HERE / "manifest.txt").write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Writes the media the format tests play: one known signal, cut in two, in every format.

    fixtures/generate.py

The signal is a formula (`signal` below), which the tests compute for themselves (crates/ffmpeg/tests/signal/mod.rs): so
there is no reference file, and every decoded frame can be checked for its value and its place. It is cut at a frame that
falls on no codec's block boundary. Playing the two halves one after the other has to give the uncut signal back.

Needs an `ffmpeg` program with libmp3lame, libvorbis and libopus. It only writes the test media; nothing of it becomes
part of the engine.
"""

import math
import pathlib
import struct
import subprocess

HERE = pathlib.Path(__file__).resolve().parent
TAU = 2 * math.pi

# Where the halves begin and end, in frames at 44.1 kHz and, for Opus, which knows no other rate, at 48 kHz.
CUTS = {44_100: (0, 30_011, 52_233), 48_000: (0, 32_687, 56_901)}


def signal(rate, frame):
    """Left: a chirp from 300 Hz upwards over a low tone. Right: two steady tones, one of them swelling."""
    t = frame / rate
    left = 0.4 * math.sin(TAU * (300 * t + 1_500 * t * t)) + 0.2 * math.sin(TAU * 110 * t)
    right = 0.3 * math.sin(TAU * 440 * t) * (1 - 0.5 * math.cos(TAU * 3 * t)) + 0.1 * math.sin(TAU * 3_000 * t)
    return left, right


def encode(name, rate, start, end, *arguments):
    samples = b"".join(struct.pack("<2f", *signal(rate, frame)) for frame in range(start, end))
    command = ["ffmpeg", "-v", "error", "-y", "-f", "f32le", "-ar", str(rate), "-ac", "2", "-i", "-"]
    command += ["-map_metadata", "-1", "-fflags", "+bitexact", "-flags:a", "+bitexact", *arguments, str(HERE / name)]
    subprocess.run(command, input=samples, check=True)


# name without the half, extension, rate, how close the samples must be ("exact" to the 16th bit, or "lossy"), arguments
FORMATS = [
    ("wav", "wav", 44_100, "exact", ["-c:a", "pcm_s16le"]),
    ("flac", "flac", 44_100, "exact", ["-c:a", "flac", "-sample_fmt", "s16"]),
    ("alac", "m4a", 44_100, "exact", ["-c:a", "alac", "-sample_fmt", "s16p"]),
    ("aac", "m4a", 44_100, "lossy", ["-c:a", "aac", "-b:a", "160k"]),
    ("mp3-vbr", "mp3", 44_100, "lossy", ["-c:a", "libmp3lame", "-q:a", "3"]),
    ("mp3-cbr", "mp3", 44_100, "lossy", ["-c:a", "libmp3lame", "-b:a", "160k"]),
    # Pages of a tenth of a second instead of one, so that a seek has pages to choose from.
    ("vorbis", "ogg", 44_100, "lossy", ["-c:a", "libvorbis", "-q:a", "6", "-page_duration", "100000"]),
    ("opus", "opus", 48_000, "lossy", ["-c:a", "libopus", "-b:a", "128k", "-page_duration", "100000"]),
    ("ogg-flac", "oga", 44_100, "exact", ["-c:a", "flac", "-sample_fmt", "s16", "-page_duration", "100000"]),
]

# Formats in which complete files can be put behind each other. The streams in such a file have different numbers.
CHAINED = ["vorbis", "opus", "ogg-flac"]

# The other PCM encodings, which need no second half: they share everything but the samples with the first.
PCM = [("u8", "u8"), ("s24", "pcm_s24le"), ("s32", "pcm_s32le"), ("f32", "pcm_f32le")]


def main():
    lines = ["# file  rate  first frame  frames  accuracy"]
    for name, extension, rate, accuracy, arguments in FORMATS:
        start, cut, end = CUTS[rate]
        for half, first, last in (("a", start, cut), ("b", cut, end)):
            file = f"{name}-{half}.{extension}"
            encode(file, rate, first, last, *arguments)
            lines.append(f"{file}  {rate}  {first}  {last - first}  {accuracy}")
    for name, extension, rate, accuracy, arguments in FORMATS:
        if name in CHAINED:
            start, cut, end = CUTS[rate]
            file, second = f"{name}-chained.{extension}", f"{name}-second.{extension}"
            encode(second, rate, cut, end, *arguments, "-serial_offset", "1")
            first = (HERE / f"{name}-a.{extension}").read_bytes()
            (HERE / file).write_bytes(first + (HERE / second).read_bytes())
            (HERE / second).unlink()
            lines.append(f"{file}  {rate}  {start}  {end - start}  {accuracy}")
    for name, codec in PCM:
        file = f"wav-{name}.wav"
        encode(file, 44_100, 0, 5_003, "-c:a", codec if codec.startswith("pcm_") else f"pcm_{codec}")
        lines.append(f"{file}  44100  0  5003  {'coarse' if name == 'u8' else 'exact'}")
    # Nothing in this one says how long it is, or what the encoder added: it is not among the others, since it cannot give
    # back what went in.
    start, cut, _ = CUTS[44_100]
    encode("bare.mp3", 44_100, start, cut, "-c:a", "libmp3lame", "-b:a", "160k", "-write_xing", "0", "-id3v2_version", "0")
    (HERE / "manifest.txt").write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()

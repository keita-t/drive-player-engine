//! `dpe` as it is used, without anything being heard.

use std::{
    fs,
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures");

fn dpe(arguments: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dpe"));
    command.current_dir(FIXTURES).args(arguments).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    // It says so little that it never waits for someone to read it.
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("{arguments:?} does not come to an end: {:?}", child.wait_with_output());
        }
        thread::sleep(Duration::from_millis(5));
    }
    child.wait_with_output().unwrap()
}

/// Renders `files` into a file named after the test. Says how many frames were heard, and what the program said.
fn render(test: &str, files: &[&str]) -> (usize, Output) {
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test).with_extension("wav");
    let output = dpe(&[&["render", out.to_str().unwrap()], files].concat());
    // After a header of 44 bytes, two samples of 4 bytes per frame.
    (fs::read(out).unwrap()[44..].len() / 8, output)
}

fn lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes).lines().map(str::to_owned).collect()
}

/// How many frames of the output `frames` frames at 44.1 kHz make.
fn at_48_khz(frames: usize) -> usize {
    (frames * 48_000).div_ceil(44_100)
}

#[test]
fn files_are_rendered_one_after_the_other() {
    let (frames, output) = render("one_after_the_other", &["flac-a.flac", "flac-b.flac"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(lines(&output.stdout), ["▶ flac-a.flac", "▶ flac-b.flac"]);
    // One more if the second came too late to be converted together with the first: this output waits for nobody.
    assert!((0..=1).contains(&(frames - at_48_khz(30_011 + 22_222))), "{frames} frames");
}

#[test]
fn a_file_that_cannot_be_played_is_passed_over() {
    for (test, files) in [
        ("first", ["manifest.txt", "wav-a.wav", "wav-b.wav"]),
        ("middle", ["wav-a.wav", "manifest.txt", "wav-b.wav"]),
        ("last", ["wav-a.wav", "wav-b.wav", "manifest.txt"]),
    ] {
        let (frames, output) = render(test, &files);
        assert!(!output.status.success(), "{test}");
        assert!((0..=1).contains(&(frames - at_48_khz(30_011 + 22_222))), "{test}: {frames} frames");
        let failed: Vec<_> = lines(&output.stdout).into_iter().filter(|line| line.starts_with('✗')).collect();
        assert_eq!(failed.len(), 1, "{test}");
        assert!(failed[0].starts_with("✗ manifest.txt: not playable"), "{test}: {failed:?}");
    }
}

/// A WAV file of `frames` frames, each of which is `value`.
fn wav(name: &str, rate: u32, frames: u32, value: f32) -> String {
    let data = value.to_le_bytes().repeat(2 * frames as usize);
    let mut bytes = Vec::new();
    for part in [&b"RIFF"[..], &(36 + data.len() as u32).to_le_bytes(), b"WAVEfmt ", &16_u32.to_le_bytes()] {
        bytes.extend_from_slice(part);
    }
    // IEEE float in stereo.
    bytes.extend([3_u16, 2].iter().flat_map(|value| value.to_le_bytes()));
    bytes.extend([rate, rate * 8].iter().flat_map(|value| value.to_le_bytes()));
    bytes.extend([8_u16, 32].iter().flat_map(|value| value.to_le_bytes()));
    for part in [&b"data"[..], &(data.len() as u32).to_le_bytes(), &data] {
        bytes.extend_from_slice(part);
    }
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::write(&path, bytes).unwrap();
    path.to_str().unwrap().to_owned()
}

/// Every event about a file this short is out of date by the time it is told.
#[test]
fn files_that_are_over_at_once_are_all_heard() {
    let files: Vec<_> = (1..=10).map(|n| wav(&format!("short-{n}.wav"), 48_000, 32, n as f32 / 16.0)).collect();
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    for _ in 0..5 {
        let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("short.wav");
        let output = dpe(&[&["render", out.to_str().unwrap()], &files[..]].concat());
        assert!(output.status.success(), "{output:?}");
        let heard: Vec<f32> = fs::read(&out).unwrap()[44..]
            .chunks(8)
            .map(|frame| f32::from_le_bytes(frame[..4].try_into().unwrap()))
            .collect();
        let expected: Vec<f32> = (1..=10).flat_map(|n| [n as f32 / 16.0; 32]).collect();
        assert_eq!(heard, expected);
    }
}

/// At another rate a file can be so short that no frame of the output falls into it. It is over without having begun.
#[test]
fn a_file_without_a_frame_of_its_own_is_passed_over() {
    let files = [("long", 192_001, 0.25), ("one", 1, 0.5), ("one-more", 1, 0.5), ("next", 9_600, 0.75)]
        .map(|(name, frames, value)| wav(&format!("fast-{name}.wav"), 192_000, frames, value));
    for _ in 0..5 {
        let (frames, output) = render("fast", &files.each_ref().map(String::as_str));
        assert!(output.status.success(), "{output:?}");
        // The second and the third are converted together with the first or begin anew, by who is faster.
        let expected = (192_001_usize + 9_600).div_ceil(4);
        assert!((0..=3).contains(&(frames - expected)), "{frames} frames instead of {expected}");
        assert_eq!(lines(&output.stdout).last().unwrap(), &format!("▶ {}", files[3]));
    }
}

#[test]
#[cfg(target_os = "linux")]
fn a_file_that_cannot_be_written_is_a_failure() {
    // Everything that is written to this device fails for want of space.
    let output = dpe(&["render", "/dev/full", "wav-a.wav", "wav-b.wav"]);
    assert!(!output.status.success());
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("No space left"), "{said}");
}

#[test]
fn a_file_is_described() {
    let output = dpe(&["info", "alac-a.m4a"]);
    assert!(output.status.success());
    let lines = lines(&output.stdout);
    assert!(lines[1].starts_with("  alac in ") && lines[1].ends_with(", 44100 Hz, 2 channels"), "{lines:?}");
    assert_eq!(lines[2], "  30011 frames, 0.681 s");
}

#[test]
fn nonsense_is_answered_with_how_to_use_it() {
    for arguments in [&[][..], &["play"], &["dance", "wav-a.wav"]] {
        let output = dpe(arguments);
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
        assert!(lines(&output.stderr)[0].starts_with("Usage"), "{arguments:?}");
    }
}

#[test]
fn info_tells_what_a_seek_has_to_read() {
    for (file, expected) in [
        ("wav-a.wav", "  a seek goes directly to the target"),
        ("flac-a.flac", "  a seek searches for the target"),
        ("bare.aac", "  a seek reads everything up to the target"),
        ("mp3-vbr-a.mp3", "  a seek reads everything up to the target, or goes directly to within 0.2 s of it"),
    ] {
        let output = dpe(&["info", file]);
        assert!(output.status.success(), "{output:?}");
        let lines = lines(&output.stdout);
        assert!(lines.iter().any(|line| line == expected), "{file}: {lines:?}");
    }
}

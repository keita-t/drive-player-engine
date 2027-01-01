//! `dpe` as it is used, without anything being heard.

use std::{
    fs,
    io::Read,
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures");

fn dpe(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dpe")).current_dir(FIXTURES).args(arguments).output().unwrap()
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

/// A WAV file of `frames` frames, each of which is `value`, in the rate of the output.
fn wav(name: &str, frames: u32, value: f32) -> String {
    let data = value.to_le_bytes().repeat(2 * frames as usize);
    let mut bytes = Vec::new();
    for part in [&b"RIFF"[..], &(36 + data.len() as u32).to_le_bytes(), b"WAVEfmt ", &16_u32.to_le_bytes()] {
        bytes.extend_from_slice(part);
    }
    // IEEE float in stereo.
    bytes.extend([3_u16, 2].iter().flat_map(|value| value.to_le_bytes()));
    bytes.extend([48_000_u32, 48_000 * 8].iter().flat_map(|value| value.to_le_bytes()));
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
    let files: Vec<_> = (1..=10).map(|n| wav(&format!("short-{n}.wav"), 32, n as f32 / 16.0)).collect();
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

#[test]
#[cfg(target_os = "linux")]
fn a_file_that_cannot_be_written_is_a_failure() {
    // Everything that is written to this device fails for want of space.
    let mut child = Command::new(env!("CARGO_BIN_EXE_dpe"))
        .current_dir(FIXTURES)
        .args(["render", "/dev/full", "wav-a.wav", "wav-b.wav"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("it does not come to an end");
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert!(!status.success());
    let mut said = String::new();
    child.stderr.unwrap().read_to_string(&mut said).unwrap();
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

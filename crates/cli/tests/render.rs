//! `dpe` as it is used, without anything being heard.

use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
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

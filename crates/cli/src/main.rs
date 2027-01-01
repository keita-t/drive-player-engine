//! `dpe`: plays files with the engine, one after the other, to hear and check what it does.

mod render;

use std::{
    env,
    error::Error,
    io::{self, IsTerminal, Write},
    path::PathBuf,
    process::ExitCode,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};

use drive_player_engine::{
    AudioOutput, ByteOrigin, Config, Engine, Event, Item, Length, LocalFile, MediaOpener, Phase, PlayingId,
};
use drive_player_engine_cpal::CpalOutput;
use drive_player_engine_ffmpeg::FfmpegOpener;
use render::WavOutput;

const USAGE: &str = "\
Usage:
  dpe play [--start SECONDS] FILE...   play the files on the default output device, without a gap between them
  dpe render OUT.wav FILE...           write what would be heard into a file, as fast as it can be decoded
  dpe info FILE...                     say what the files are";

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let outcome = match arguments.as_slice() {
        ["play", "--start", start, files @ ..] if !files.is_empty() => {
            match start.parse().map(Duration::try_from_secs_f64) {
                Ok(Ok(start)) => play(CpalOutput::new(), files, start),
                _ => Err(format!("{start} is not a number of seconds").into()),
            }
        }
        ["play", files @ ..] if !files.is_empty() => play(CpalOutput::new(), files, Duration::ZERO),
        ["render", out, files @ ..] if !files.is_empty() => play(WavOutput::new(out), files, Duration::ZERO),
        ["info", files @ ..] if !files.is_empty() => files.iter().try_for_each(|file| describe(file)),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dpe: {error}");
            ExitCode::FAILURE
        }
    }
}

fn file(path: &str) -> LocalFile {
    LocalFile(PathBuf::from(path))
}

/// Plays `files` one after the other, the first from `start` on.
fn play(output: impl AudioOutput + 'static, files: &[&str], start: Duration) -> Result<(), Box<dyn Error>> {
    let (sender, events) = mpsc::channel();
    let engine = Engine::new(Config::default(), FfmpegOpener, output, move |event| {
        let _ = sender.send(event);
    });
    let item = |index: usize| files.get(index).map(|path| Item::new(file(path)));
    let first = item(0).ok_or("there is nothing to play")?.starting_at(start);
    // Which file each playing is.
    let mut playings = vec![(engine.load(first, true), 0)];
    let index_of = |playings: &[(PlayingId, usize)], playing| {
        playings.iter().find(|(id, _)| *id == playing).map_or(0, |(_, index)| *index)
    };
    let mut failed = false;
    loop {
        show_position(&engine);
        let event = match events.recv_timeout(Duration::from_millis(500)) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let current = engine.snapshot().playing;
        match event {
            Event::Started { playing } => {
                let index = index_of(&playings, playing);
                say(&format!("▶ {}", files[index]));
                // If it is over already, its end is told next, and leads on.
                if let Some(next) = item(index + 1)
                    && let Ok(next) = engine.set_next(playing, next)
                {
                    playings.push((next, index + 1));
                }
            }
            Event::Failed { playing, error } => {
                failed = true;
                let index = index_of(&playings, playing);
                say(&format!("✗ {}: {error}", files[index]));
                let Some(next) = item(index + 1) else {
                    if current == Some(playing) {
                        break;
                    } else {
                        continue;
                    };
                };
                let next = match current {
                    Some(current) if current != playing => engine.set_next(current, next),
                    _ => Ok(engine.load(next, true)),
                };
                playings.extend(next.map(|next| (next, index + 1)));
            }
            Event::StateChanged { phase: Phase::Ended, .. } => {
                let index = current.map_or(0, |current| index_of(&playings, current));
                match item(index + 1).filter(|_| playings.last().is_some_and(|(_, last)| *last == index)) {
                    Some(next) => playings.push((engine.load(next, true), index + 1)),
                    None => break,
                }
            }
            _ => {}
        }
    }
    say("");
    // A device may be a little behind what it says, and closing it would swallow the rest.
    thread::sleep(Duration::from_millis(200));
    if failed { Err("not everything could be played".into()) } else { Ok(()) }
}

/// Writes a line over the position.
fn say(line: &str) {
    if io::stdout().is_terminal() {
        print!("\r\x1b[K");
    }
    if !line.is_empty() {
        println!("{line}");
    }
}

fn show_position(engine: &Engine) {
    if io::stdout().is_terminal() {
        let snapshot = engine.snapshot();
        let duration = snapshot.duration.map_or_else(|| "?".to_owned(), clock);
        print!("\r\x1b[K  {} / {duration}  {:?}", clock(snapshot.position), snapshot.phase);
        let _ = io::stdout().flush();
    }
}

fn clock(time: Duration) -> String {
    format!("{}:{:02}", time.as_secs() / 60, time.as_secs() % 60)
}

fn describe(path: &str) -> Result<(), Box<dyn Error>> {
    let bytes = file(path).source();
    let size = bytes.open()?;
    let reader = FfmpegOpener.open(bytes, size)?;
    let info = reader.info();
    let (frames, exactness) = match info.length {
        Length::Exact(frames) => (frames, ""),
        Length::Estimated(frames) => (frames, " (estimated)"),
        Length::Unknown => (0, " (unknown)"),
    };
    println!("{path}");
    println!("  {} in {}, {} Hz, {} channels", info.codec, info.container, info.sample_rate, info.speakers.len());
    println!("  {frames} frames, {:.3} s{exactness}", frames as f64 / f64::from(info.sample_rate));
    if let Some(bits) = info.bits_per_sample {
        println!("  {bits} bits per sample");
    }
    if let Some(rate) = info.bit_rate {
        println!("  {} kbit/s", rate / 1_000);
    }
    Ok(())
}

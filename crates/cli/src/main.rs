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
    AudioOutput, ByteOrigin, Config, Engine, Event, Item, Length, LocalFile, MediaOpener, PlaybackError, PlayingId,
    Seeking,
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
        ["render", out, files @ ..] if !files.is_empty() => {
            let output = WavOutput::new(out);
            let outcome = output.outcome();
            play(output, files, Duration::ZERO).and_then(|()| Ok(outcome.check()?))
        }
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

fn file_at(path: &str) -> LocalFile {
    LocalFile(PathBuf::from(path))
}

/// One playing, and which of the files it is of.
#[derive(Clone, Copy)]
struct Given {
    playing: PlayingId,
    file: usize,
}

/// Plays `files` one after the other, the first from `start` on.
///
/// What an event says may be over when it is read here, and something else be current: the files can be shorter than it
/// takes to hear of them. So where the program is follows from the events alone, each of which names its playing, and
/// never from what the engine does by now.
fn play(output: impl AudioOutput + 'static, files: &[&str], start: Duration) -> Result<(), Box<dyn Error>> {
    let (sender, events) = mpsc::channel();
    let engine = Engine::new(Config::default(), FfmpegOpener, output, move |event| {
        let _ = sender.send(event);
    });
    let item = |file: usize| files.get(file).map(|path| Item::new(file_at(path)));
    let first = item(0).ok_or("there is nothing to play")?.starting_at(start);
    let mut current = Given { playing: engine.load(first, true), file: 0 };
    // What was said to follow the current one, and the file that is to be given after that.
    let (mut following, mut upcoming) = (None, 1);
    let mut failed = false;
    loop {
        show_position(&engine);
        let event = match events.recv_timeout(Duration::from_millis(500)) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match event {
            Event::Started { playing } if playing == current.playing => say(&format!("▶ {}", files[current.file])),
            Event::Ended { playing } if playing == current.playing => {
                // With nothing after it, what is said to follow it now is current at once. That happens when it ends without
                // having begun, because it has no sound or less than a frame.
                let next = match (following.take(), item(upcoming)) {
                    (Some(next), _) => next,
                    (None, Some(next)) => {
                        upcoming += 1;
                        Given { playing: engine.set_next(playing, next)?, file: upcoming - 1 }
                    }
                    (None, None) => break,
                };
                current = next;
                continue;
            }
            // No other file will do better.
            Event::Failed { error: PlaybackError::Output(error), .. } => return Err(error.to_string().into()),
            Event::Failed { playing, error } => {
                let Some(given) =
                    [Some(current), following].into_iter().flatten().find(|given| given.playing == playing)
                else {
                    // It was replaced since.
                    continue;
                };
                failed = true;
                say(&format!("✗ {}: {error}", files[given.file]));
                (following, upcoming) = (None, given.file + 1);
                if given.playing == current.playing {
                    let Some(next) = item(upcoming) else { break };
                    current = Given { playing: engine.load(next, true), file: upcoming };
                    upcoming += 1;
                    continue;
                }
            }
            _ => continue,
        }
        // Nothing was said to follow the current one yet, so it still is current, however long it has been over.
        if let Some(next) = item(upcoming) {
            following = Some(Given { playing: engine.set_next(current.playing, next)?, file: upcoming });
            upcoming += 1;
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
    let bytes = file_at(path).source();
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
    let seeking = match info.seeking {
        Seeking::Direct => "goes directly to the target".to_owned(),
        Seeking::Search => "searches for the target".to_owned(),
        Seeking::ReadThrough { estimate: None } => "reads everything up to the target".to_owned(),
        Seeking::ReadThrough { estimate: Some(error) } => {
            let tenths = (error.as_secs_f64() * 10.0).ceil();
            format!("reads everything up to the target, or goes directly to within {:.1} s of it", tenths / 10.0)
        }
    };
    println!("  a seek {seeking}");
    if let Some(bits) = info.bits_per_sample {
        println!("  {bits} bits per sample");
    }
    if let Some(rate) = info.bit_rate {
        println!("  {} kbit/s", rate / 1_000);
    }
    Ok(())
}

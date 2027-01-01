//! Turning the audio of one item after another into one signal in the output's rate.

use crate::{output::StreamSpec, resample::Resampler};

/// The conversion of everything that goes onto the tape.
///
/// It belongs to the tape and not to an item: items of the same rate run through it as one signal, so that where they
/// meet the output is exactly what it would be had they never been apart. Its state can be copied, and a copy taken
/// before something was added takes that addition back.
#[derive(Clone)]
pub(crate) struct Converter {
    rate: u32,
    channels: usize,
    /// At work on a signal of another rate; `None` while there is nothing to convert.
    resampler: Option<Resampler>,
    /// A resampler nothing has gone through yet, for the rate that was needed last. Working out its filters takes longer
    /// than a seek should.
    unused: Option<Resampler>,
}

impl Converter {
    pub fn new(spec: StreamSpec) -> Self {
        Self { rate: spec.sample_rate, channels: usize::from(spec.channels), resampler: None, unused: None }
    }

    /// What is pushed from now on has `rate` frames per second and follows what was pushed so far. If the rate changes,
    /// the signal so far ends here, and what it still owed is appended to `out`.
    pub fn follow_with(&mut self, rate: u32, out: &mut Vec<f32>) {
        let current = self.resampler.as_ref().map_or(self.rate, Resampler::from);
        if rate == current {
            return;
        }
        self.finish(out);
        if rate != self.rate {
            if self.unused.as_ref().is_none_or(|unused| unused.from() != rate) {
                self.unused = Some(Resampler::new(rate, self.rate, self.channels));
            }
            self.resampler = self.unused.clone();
        }
    }

    /// Converts the next frames, already in the output's channels, and appends what they complete to `out`.
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        match &mut self.resampler {
            Some(resampler) => resampler.push(samples, out),
            None => out.extend_from_slice(samples),
        }
    }

    /// How many frames of what was pushed so far are still to come out.
    pub fn owed(&self) -> usize {
        self.resampler.as_ref().map_or(0, Resampler::owed)
    }

    /// Ends the signal, and appends what it still owed to `out`.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if let Some(resampler) = self.resampler.take() {
            resampler.finish(out);
        }
    }

    /// Forgets the signal so far: what follows begins anew.
    pub fn reset(&mut self) {
        self.resampler = None;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const OUTPUT: StreamSpec = StreamSpec { sample_rate: 48_000, channels: 1, latency: Duration::ZERO };

    fn ramp(frames: usize) -> Vec<f32> {
        (0..frames).map(|n| (n as f32 * 0.05).sin()).collect()
    }

    #[test]
    fn the_outputs_own_rate_is_not_touched() {
        let mut converter = Converter::new(OUTPUT);
        let (signal, mut out) = (ramp(1_000), Vec::new());
        converter.follow_with(48_000, &mut out);
        converter.push(&signal, &mut out);
        assert_eq!(converter.owed(), 0);
        converter.finish(&mut out);
        assert_eq!(out, signal);
    }

    #[test]
    fn items_of_one_rate_are_converted_as_one_signal() {
        let signal = ramp(6_000);
        let convert = |parts: &[&[f32]]| {
            let (mut converter, mut out) = (Converter::new(OUTPUT), Vec::new());
            for part in parts {
                converter.follow_with(44_100, &mut out);
                converter.push(part, &mut out);
            }
            converter.finish(&mut out);
            out
        };
        assert_eq!(convert(&[&signal[..2_345], &signal[2_345..]]), convert(&[&signal]));
    }

    #[test]
    fn a_change_of_rate_ends_one_signal_before_the_next() {
        let (mut converter, mut out) = (Converter::new(OUTPUT), Vec::new());
        converter.follow_with(44_100, &mut out);
        converter.push(&ramp(441), &mut out);
        let owed = converter.owed();
        assert!(owed > 0);
        assert_eq!(out.len() + owed, 480);
        converter.follow_with(48_000, &mut out);
        assert_eq!(out.len(), 480);
        converter.push(&[0.5; 10], &mut out);
        assert_eq!(out[480..], [0.5; 10]);
    }

    #[test]
    fn a_copy_takes_an_addition_back() {
        let signal = ramp(3_000);
        let (mut converter, mut out) = (Converter::new(OUTPUT), Vec::new());
        converter.follow_with(44_100, &mut out);
        converter.push(&signal, &mut out);
        let (before, length) = (converter.clone(), out.len());

        converter.push(&[1.0; 500], &mut out);
        out.truncate(length);
        converter = before;
        converter.finish(&mut out);

        let (mut plain, mut expected) = (Converter::new(OUTPUT), Vec::new());
        plain.follow_with(44_100, &mut expected);
        plain.push(&signal, &mut expected);
        plain.finish(&mut expected);
        assert_eq!(out, expected);
    }
}

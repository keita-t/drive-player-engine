//! Sample rate conversion whose timing is exact.
//!
//! The output has one rate and the media have theirs. Converting between them is part of the engine, and not left to a
//! decoder library or the platform, because it is where time is most easily lost: a converter that hides how many frames
//! it holds back, or that starts anew at every item, leaves a gap or a click where two items meet.
//!
//! Output frame `m` is the input's sound at the time `m * step / phases`, in input frames: a fraction that is kept as
//! integers and never rounded. So it is known at any moment how many frames the input so far amounts to
//! ([`Resampler::owed`]), two items can run through one converter without a trace of where they meet, and a copy of a
//! converter continues exactly like the original.

use std::{f64::consts::PI, sync::Arc};

/// How far below the signal everything the conversion adds stays, in dB.
const ATTENUATION: f64 = 100.0;

/// The share of the lower rate's band that passes unchanged: 20 kHz of a 44.1 kHz stream.
const PASSBAND: f64 = 0.907;

/// The sums are formed this many products at a time, which the compiler turns into vector instructions. More of them, or
/// a cleverer way to add them up in the end, came out slower where it was measured (x86-64 with SSE2).
const LANES: usize = 8;

/// The finest division of an input frame that gets filters of its own. Every ratio between the usual rates needs fewer
/// (8 kHz to 44.1 kHz, the worst of them, 441). A ratio beyond that is still timed exactly; its frames take the filter
/// of the closest division.
const MAX_PHASES: u32 = 4096;

/// The filters of one ratio: a windowed sinc, sampled for each position an output frame can have between two input
/// frames.
struct Filters {
    /// An output frame is `step / phases` input frames after the one before it.
    step: u32,
    phases: u32,
    /// How many input frames make one output frame.
    taps: usize,
    /// How many of the `phases` have filters of their own.
    banks: u32,
    coefficients: Vec<f32>,
}

impl Filters {
    fn new(from: u32, to: u32) -> Self {
        let divisor = gcd(from, to);
        let (step, phases) = (from / divisor, to / divisor);
        let banks = phases.min(MAX_PHASES);

        // In cycles per input frame: the band ends at half the lower rate, and what lies beyond folds back to the far
        // side of the transition, which is therefore centered on that edge.
        let edge = 0.5 * (f64::from(to) / f64::from(from)).min(1.0);
        let transition = 2.0 * edge * (1.0 - PASSBAND);
        // Kaiser's estimates for a window of this attenuation.
        let beta = 0.1102 * (ATTENUATION - 8.7);
        let taps = ((ATTENUATION - 7.95) / (2.285 * 2.0 * PI * transition)).ceil() as usize;
        let taps = (taps + 1).next_multiple_of(LANES);

        let half = (taps / 2) as f64;
        let mut coefficients = Vec::with_capacity(banks as usize * taps);
        for bank in 0..banks {
            let offset = f64::from(bank) / f64::from(banks);
            let filter: Vec<f64> = (0..taps)
                .map(|tap| {
                    // The distance from the output frame to this input frame.
                    let x = tap as f64 - (half - 1.0) - offset;
                    sinc(2.0 * edge * x) * kaiser(x / half, beta)
                })
                .collect();
            // Every filter passes a constant signal unchanged, whatever its position.
            let sum: f64 = filter.iter().sum();
            coefficients.extend(filter.iter().map(|value| (value / sum) as f32));
        }
        Self { step, phases, taps, banks, coefficients }
    }

    fn at(&self, phase: u32) -> &[f32] {
        let bank = (u64::from(phase) * u64::from(self.banks) / u64::from(self.phases)) as usize;
        &self.coefficients[bank * self.taps..][..self.taps]
    }

    /// The input frames before an output frame's own that its filter reaches back to.
    fn lead(&self) -> usize {
        self.taps / 2 - 1
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) }
}

fn kaiser(x: f64, beta: f64) -> f64 {
    if x.abs() >= 1.0 { 0.0 } else { bessel_i0(beta * (1.0 - x * x).sqrt()) / bessel_i0(beta) }
}

/// The modified Bessel function of the first kind and order zero, by its power series.
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut n) = (1.0, 1.0, 1.0);
    while term > sum * 1e-17 {
        term *= (x / (2.0 * n)).powi(2);
        sum += term;
        n += 1.0;
    }
    sum
}

/// Converts one continuous signal from one rate to another. A clone goes on exactly as the original would.
#[derive(Clone)]
pub(crate) struct Resampler {
    filters: Arc<Filters>,
    from: u32,
    /// Per channel, the input frames that output frames still to come are made of.
    input: Vec<Vec<f32>>,
    /// Where the next output frame lies: in the input frame at this index of `input` ...
    at: usize,
    /// ... plus `phase / phases`.
    phase: u32,
}

impl Resampler {
    /// A converter from `from` to `to` frames per second, before a signal that begins out of silence.
    pub fn new(from: u32, to: u32, channels: usize) -> Self {
        let filters = Arc::new(Filters::new(from, to));
        let lead = filters.lead();
        Self { filters, from, input: vec![vec![0.0; lead]; channels], at: lead, phase: 0 }
    }

    /// The input's rate.
    pub fn from(&self) -> u32 {
        self.from
    }

    /// Takes the next interleaved input frames and appends the output frames they complete to `out`.
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        let channels = self.input.len();
        for (channel, input) in self.input.iter_mut().enumerate() {
            input.extend(samples.iter().skip(channel).step_by(channels));
        }
        self.convert(out);
    }

    /// How many output frames the input so far still gives, whether they can be computed yet or not: those that begin
    /// before the input ends.
    pub fn owed(&self) -> usize {
        let left = (self.input[0].len() - self.at) as u64 * u64::from(self.filters.phases);
        left.saturating_sub(u64::from(self.phase)).div_ceil(u64::from(self.filters.step)) as usize
    }

    /// Ends the signal: appends the frames still owed, with silence after the last input frame.
    pub fn finish(mut self, out: &mut Vec<f32>) {
        let owed = self.owed();
        let have = out.len();
        for input in &mut self.input {
            input.resize(input.len() + self.filters.taps / 2, 0.0);
        }
        self.convert(out);
        debug_assert_eq!(out.len() - have, owed * self.input.len());
    }

    /// Computes every output frame whose filter the input covers.
    fn convert(&mut self, out: &mut Vec<f32>) {
        let filters = &*self.filters;
        let (reach, lead) = (filters.taps, filters.lead());
        let len = self.input[0].len();
        while self.at - lead + reach <= len {
            let filter = filters.at(self.phase);
            out.extend(self.input.iter().map(|input| dot(filter, &input[self.at - lead..][..reach])));
            let next = u64::from(self.phase) + u64::from(filters.step);
            self.at += (next / u64::from(filters.phases)) as usize;
            self.phase = (next % u64::from(filters.phases)) as u32;
        }
        // Input that no filter reaches back to any more.
        let done = self.at - lead;
        for input in &mut self.input {
            input.drain(..done);
        }
        self.at -= done;
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0.0_f32; LANES];
    for (a, b) in a.as_chunks::<LANES>().0.iter().zip(b.as_chunks::<LANES>().0) {
        for lane in 0..LANES {
            sums[lane] += a[lane] * b[lane];
        }
    }
    sums.iter().sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATES: [u32; 9] = [8_000, 11_025, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 192_000];

    fn tone(frequency: f64, rate: u32, frames: usize) -> Vec<f32> {
        (0..frames).map(|n| (2.0 * PI * frequency * n as f64 / f64::from(rate)).sin() as f32 * 0.5).collect()
    }

    fn convert(input: &[f32], from: u32, to: u32, block: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(from, to, 1);
        let mut out = Vec::new();
        for block in input.chunks(block) {
            resampler.push(block, &mut out);
        }
        resampler.finish(&mut out);
        out
    }

    /// How far `out` is from the same tone sampled at its own rate, in dB below the tone, away from the ends.
    fn distance(out: &[f32], frequency: f64, rate: u32) -> f64 {
        let ideal = tone(frequency, rate, out.len());
        let middle = out.len() / 4..out.len() * 3 / 4;
        let error: f64 = middle.clone().map(|n| f64::from(out[n] - ideal[n]).powi(2)).sum();
        let signal: f64 = middle.map(|n| f64::from(ideal[n]).powi(2)).sum();
        10.0 * (signal / error).log10()
    }

    #[test]
    fn gives_exactly_the_frames_that_begin_within_the_input() {
        for from in RATES {
            for to in RATES {
                for frames in [0_usize, 1, 2, 147, 1_000, 4_001] {
                    let out = convert(&vec![0.25; frames], from, to, 333);
                    let expected = (frames as u64 * u64::from(to)).div_ceil(u64::from(from));
                    assert_eq!(out.len() as u64, expected, "{frames} frames from {from} to {to} Hz");
                }
            }
        }
    }

    #[test]
    fn tones_keep_their_time_and_shape() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (22_050, 48_000), (96_000, 48_000), (192_000, 44_100)] {
            for frequency in [100.0, 1_000.0, 0.4 * f64::from(from.min(to))] {
                let out = convert(&tone(frequency, from, from as usize / 2), from, to, 1152);
                let distance = distance(&out, frequency, to);
                assert!(distance > 90.0, "{frequency} Hz from {from} to {to} Hz is only {distance:.1} dB clean");
            }
        }
    }

    #[test]
    fn what_the_lower_rate_cannot_carry_is_silent_and_not_folded_back() {
        let out = convert(&tone(30_000.0, 96_000, 48_000), 96_000, 44_100, 1152);
        let middle = &out[out.len() / 4..out.len() * 3 / 4];
        let peak = middle.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(peak < 0.5 * 10.0_f32.powf(-90.0 / 20.0), "an alias of {peak}");
    }

    #[test]
    fn unusual_ratios_are_timed_exactly_too() {
        let (from, to) = (44_101, 48_000);
        let out = convert(&tone(1_000.0, from, 44_101), from, to, 1152);
        assert_eq!(out.len(), 48_000);
        assert!(distance(&out, 1_000.0, to) > 80.0);
    }

    #[test]
    fn blocks_of_any_size_give_the_same_sound() {
        let input = tone(997.0, 44_100, 10_000);
        let whole = convert(&input, 44_100, 48_000, input.len());
        for block in [1, 7, 1_024, 4_096] {
            assert_eq!(convert(&input, 44_100, 48_000, block), whole, "blocks of {block}");
        }
    }

    #[test]
    fn a_clone_goes_on_like_the_original() {
        let input = tone(997.0, 44_100, 9_000);
        let (first, second) = input.split_at(4_321);
        let mut original = Resampler::new(44_100, 48_000, 1);
        let mut head = Vec::new();
        original.push(first, &mut head);

        let copy = original.clone();
        original.push(&vec![0.9; 2_000], &mut Vec::new());

        let mut copy = copy;
        copy.push(second, &mut head);
        copy.finish(&mut head);
        assert_eq!(head, convert(&input, 44_100, 48_000, input.len()));
    }

    #[test]
    fn owed_frames_are_known_before_they_can_be_computed() {
        for (from, to) in [(44_100, 48_000), (192_000, 8_000), (8_000, 192_000)] {
            let mut resampler = Resampler::new(from, to, 1);
            let (mut out, mut pushed) = (Vec::new(), 0_u64);
            for block in [1_usize, 5, 700, 64, 1_152, 3] {
                resampler.push(&vec![0.0; block], &mut out);
                pushed += block as u64;
                let total = (pushed * u64::from(to)).div_ceil(u64::from(from));
                assert_eq!(
                    (out.len() + resampler.owed()) as u64,
                    total,
                    "after {pushed} frames from {from} to {to} Hz"
                );
            }
        }
    }

    #[test]
    fn channels_do_not_mix() {
        let (left, right) = (tone(500.0, 44_100, 5_000), tone(1_500.0, 44_100, 5_000));
        let both: Vec<f32> = left.iter().zip(&right).flat_map(|(left, right)| [*left, *right]).collect();
        let mut resampler = Resampler::new(44_100, 48_000, 2);
        let mut out = Vec::new();
        resampler.push(&both, &mut out);
        resampler.finish(&mut out);
        let channel = |channel| out.iter().skip(channel).step_by(2).copied().collect::<Vec<_>>();
        assert_eq!(channel(0), convert(&left, 44_100, 48_000, 5_000));
        assert_eq!(channel(1), convert(&right, 44_100, 48_000, 5_000));
    }
}

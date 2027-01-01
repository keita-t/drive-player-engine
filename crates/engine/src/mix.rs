//! Fitting the channels of a media to those of the output.

use crate::media::Speaker;

/// What one channel contributes to another it shares the sound of, so that its power stays the same: 1/√2.
const SHARED: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Turns frames of one channel arrangement into frames of the output's channel count.
pub(crate) enum Mixer {
    /// The frames are already what the output takes.
    Pass,
    /// Each output channel is a weighted sum of the input's, `gains` holding the weights output by output.
    Sum { inputs: usize, outputs: usize, gains: Vec<f32> },
}

impl Mixer {
    /// Mixes `speakers` for an output of one channel, or of two or more, of which the first two are left and right.
    pub fn new(speakers: &[Speaker], outputs: usize) -> Self {
        let as_is: &[Speaker] = match outputs {
            1 => &[Speaker::FrontCenter],
            2 => &[Speaker::FrontLeft, Speaker::FrontRight],
            _ => &[],
        };
        if speakers == as_is {
            return Self::Pass;
        }
        let sides = [0, 1].map(|side| speakers.iter().map(|speaker| stereo_gains(*speaker)[side]).collect::<Vec<_>>());
        let mut gains = match outputs {
            1 => sides[0].iter().zip(&sides[1]).map(|(left, right)| left + right).collect(),
            _ => [&sides[0][..], &sides[1][..], &vec![0.0; (outputs - 2) * speakers.len()]].concat(),
        };
        // Several channels at full scale must not add up to more than full scale.
        let loudest = gains.chunks(speakers.len().max(1)).map(|row| row.iter().sum()).fold(1.0_f32, f32::max);
        gains.iter_mut().for_each(|gain| *gain /= loudest);
        Self::Sum { inputs: speakers.len(), outputs, gains }
    }

    /// The same frames for the output, in `mixed` unless they can be used as they are.
    pub fn mix<'a>(&self, samples: &'a [f32], mixed: &'a mut Vec<f32>) -> &'a [f32] {
        match self {
            Self::Pass => samples,
            Self::Sum { inputs, outputs, gains } => {
                mixed.clear();
                mixed.reserve(samples.len() / inputs * outputs);
                for frame in samples.chunks_exact(*inputs) {
                    mixed.extend(
                        gains
                            .chunks_exact(*inputs)
                            .map(|row| row.iter().zip(frame).map(|(gain, sample)| gain * sample).sum::<f32>()),
                    );
                }
                mixed
            }
        }
    }
}

/// How much of a speaker's sound goes to the left and to the right of a stereo pair (ITU-R BS.775). The low frequency
/// channel is left out, as is usual: it repeats what small speakers could not play anyway.
fn stereo_gains(speaker: Speaker) -> [f32; 2] {
    match speaker {
        Speaker::FrontLeft => [1.0, 0.0],
        Speaker::FrontRight => [0.0, 1.0],
        Speaker::FrontCenter => [SHARED, SHARED],
        Speaker::BackLeft | Speaker::SideLeft => [SHARED, 0.0],
        Speaker::BackRight | Speaker::SideRight => [0.0, SHARED],
        Speaker::BackCenter => [0.5, 0.5],
        Speaker::LowFrequency | Speaker::Other => [0.0, 0.0],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Speaker::*;

    fn mix(speakers: &[Speaker], outputs: usize, frame: &[f32]) -> Vec<f32> {
        Mixer::new(speakers, outputs).mix(frame, &mut Vec::new()).to_vec()
    }

    #[test]
    fn matching_channels_pass_untouched() {
        assert!(matches!(Mixer::new(&[FrontLeft, FrontRight], 2), Mixer::Pass));
        assert!(matches!(Mixer::new(&[FrontCenter], 1), Mixer::Pass));
    }

    #[test]
    fn mono_is_heard_from_both_sides() {
        let out = mix(&[FrontCenter], 2, &[1.0, -0.5]);
        assert_eq!(out.len(), 4);
        assert_eq!((out[0], out[2]), (out[1], out[3]));
        assert!(out[0] > 0.7);
    }

    #[test]
    fn stereo_folds_to_mono_without_overflowing() {
        assert_eq!(mix(&[FrontLeft, FrontRight], 1, &[1.0, 1.0, 1.0, -1.0]), [1.0, 0.0]);
    }

    #[test]
    fn surround_folds_to_stereo_without_overflowing() {
        let surround = [FrontLeft, FrontRight, FrontCenter, LowFrequency, SideLeft, SideRight];
        let full = mix(&surround, 2, &[1.0; 6]);
        assert!(full.iter().all(|sample| (sample - 1.0).abs() < 1e-6), "{full:?}");
        let left = mix(&surround, 2, &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        assert!(left[0] > 0.6 && left[1] == 0.0, "{left:?}");
        assert_eq!(mix(&surround, 2, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0]), [0.0, 0.0]);
    }

    #[test]
    fn further_output_channels_stay_silent() {
        assert_eq!(mix(&[FrontLeft, FrontRight], 4, &[0.5, 0.25]), [0.5, 0.25, 0.0, 0.0]);
    }
}

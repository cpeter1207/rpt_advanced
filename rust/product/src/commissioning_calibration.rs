//! Level decisions from bounded observations, outside the serial audio callback.

use crate::status_meter::SpeechLevels;
use rpt_advanced_core::audio::DtmfDetector;

const REFERENCE_VOICE_PEAK: f64 = -10.5;
const TARGET_VOICE_RMS: f64 = -24.0;
const TARGET_VOICE_LUFS: f64 = -23.0;
const VOICE_AVERAGE_TOLERANCE: f64 = 6.0;
const VOICE_PEAK_TOLERANCE: f64 = 1.0;
const TARGET_CTCSS_CODES: f64 = 2_400.0;

fn voice_gain_delta(levels: SpeechLevels) -> Option<f64> {
    // Include the positive digital rail when native PCM uses signed 16-bit scaling.
    let peak = levels
        .peak_dbfs
        .filter(|value| value.is_finite() && *value < -0.001)?;
    let rms = levels.rms_dbfs.filter(|value| value.is_finite())?;
    let lufs = levels.lufs.filter(|value| value.is_finite())?;
    let loudness = ((TARGET_VOICE_RMS - rms) + (TARGET_VOICE_LUFS - lufs)) * 0.5;
    // A single gain cannot change crest factor. Keep the reference peak as the ceiling.
    Some(loudness.min(REFERENCE_VOICE_PEAK - peak))
}

pub(crate) fn fit_voice_gain(levels: SpeechLevels, current_gain: f64) -> Option<f64> {
    let gain = (current_gain + voice_gain_delta(levels)?).clamp(-30.0, 30.0);
    let corrected = shifted_speech_levels(levels, gain - current_gain);
    (corrected.peak_dbfs? <= REFERENCE_VOICE_PEAK + VOICE_PEAK_TOLERANCE
        && (corrected.rms_dbfs? - TARGET_VOICE_RMS).abs() <= VOICE_AVERAGE_TOLERANCE
        && (corrected.lufs? - TARGET_VOICE_LUFS).abs() <= VOICE_AVERAGE_TOLERANCE)
        .then_some(gain)
}

pub(crate) fn shifted_speech_levels(levels: SpeechLevels, delta: f64) -> SpeechLevels {
    SpeechLevels {
        peak_dbfs: levels.peak_dbfs.map(|level| level + delta),
        rms_dbfs: levels.rms_dbfs.map(|level| level + delta),
        lufs: levels.lufs.map(|level| level + delta),
    }
}

pub(crate) fn ctcss_gain_delta(peak_codes: f64) -> Option<f64> {
    (peak_codes.is_finite() && peak_codes > 0.0)
        .then(|| (20.0 * (TARGET_CTCSS_CODES / peak_codes).log10()).clamp(-12.0, 12.0))
}

fn dtmf_peak(samples: &[f32], expected: &[char]) -> Option<f64> {
    if samples.is_empty()
        || samples.len() > 48_000 * 12
        || expected.is_empty()
        || expected.len() > 16
    {
        return None;
    }
    let peak = samples.iter().try_fold(0.0_f32, |peak, &sample| {
        sample.is_finite().then(|| peak.max(sample.abs()))
    })?;
    (peak > 0.0 && peak < 1.0).then_some(f64::from(peak))
}

/// Replay only the captured operator probe, using the same RF detector as normal service.
pub(crate) fn fit_dtmf(samples: &[f32], expected: &[char], current_gain: f64) -> Option<f64> {
    let peak = dtmf_peak(samples, expected)?;
    let upper = (20.0 * (0.9 / peak).log10()).min(30.0);
    let base = current_gain.min(upper).max(-30.0);
    let mut levels: Vec<_> = (-5..=5)
        .map(|step| f64::from(step * 6))
        .filter(|gain| *gain <= upper)
        .collect();
    levels.push(base);
    levels.sort_by(|left, right| (left - base).abs().total_cmp(&(right - base).abs()));
    levels.dedup();
    let mut scratch = [0.0_f32; 960];
    let mut passing = None;
    for gain in levels {
        if decodes_at_gain(samples, expected, gain, &mut scratch)? {
            passing = Some(gain);
            break;
        }
    }
    let gain = passing?;
    // Prefer a nearby detector level that also decodes with variation in applied gain.
    for candidate in [gain, (gain + 3.0).min(upper), (gain - 3.0).max(-30.0)] {
        if candidate + 1.5 <= upper
            && candidate - 1.5 >= -30.0
            && decodes_at_gain(samples, expected, candidate - 1.5, &mut scratch)?
            && decodes_at_gain(samples, expected, candidate, &mut scratch)?
            && decodes_at_gain(samples, expected, candidate + 1.5, &mut scratch)?
        {
            return Some(candidate);
        }
    }
    Some(gain)
}

fn decodes_at_gain(
    samples: &[f32],
    expected: &[char],
    gain: f64,
    scratch: &mut [f32],
) -> Option<bool> {
    let mut detector = DtmfDetector::new(false).ok()?;
    let multiplier = 10.0_f64.powf(gain / 20.0) as f32;
    let mut next = expected.iter();
    let mut exact = true;
    for input in samples.chunks(scratch.len()) {
        let samples = &mut scratch[..input.len()];
        samples
            .iter_mut()
            .zip(input)
            .for_each(|(dst, sample)| *dst = sample * multiplier);
        detector.process(true, samples, |digit| exact &= next.next() == Some(&digit));
        if !exact {
            return Some(false);
        }
    }
    detector.process(false, &mut [], |digit| exact &= next.next() == Some(&digit));
    Some(exact && next.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_gain_preserves_headroom_while_approaching_both_average_targets() {
        let levels = |peak, rms, lufs| SpeechLevels {
            peak_dbfs: Some(peak),
            rms_dbfs: Some(rms),
            lufs: Some(lufs),
        };
        assert_eq!(voice_gain_delta(levels(-18.0, -28.0, -27.0)), Some(4.0));
        assert_eq!(voice_gain_delta(levels(-11.0, -28.0, -27.0)), Some(0.5));
        assert_eq!(voice_gain_delta(levels(-6.0, -21.0, -19.0)), Some(-4.5));
        assert_eq!(voice_gain_delta(levels(f64::NAN, -28.0, -27.0)), None);
    }

    #[test]
    fn voice_gain_refuses_pcm_that_has_already_clipped() {
        assert_eq!(
            voice_gain_delta(SpeechLevels {
                peak_dbfs: Some(0.0),
                rms_dbfs: Some(-24.0),
                lufs: Some(-23.0),
            }),
            None
        );
    }

    #[test]
    fn voice_gain_fits_a_clean_capture_with_realistic_crest_factor() {
        let levels = |peak, rms, lufs| SpeechLevels {
            peak_dbfs: Some(peak),
            rms_dbfs: Some(rms),
            lufs: Some(lufs),
        };
        assert_eq!(fit_voice_gain(levels(-18.0, -28.0, -27.0), 0.0), Some(4.0));
        assert_eq!(fit_voice_gain(levels(-11.0, -28.0, -27.0), 0.0), Some(0.5));
        assert_eq!(fit_voice_gain(levels(-11.0, -40.0, -39.0), 0.0), None);
        assert_eq!(fit_voice_gain(levels(-65.0, -75.0, -74.0), 0.0), None);
        assert_eq!(fit_voice_gain(levels(-6.0, -21.0, -19.0), -29.5), None);
    }

    #[test]
    fn ctcss_adjustment_uses_decoder_peak_and_bounds_each_feedback_step() {
        assert_eq!(ctcss_gain_delta(2_400.0), Some(0.0));
        assert!((ctcss_gain_delta(1_200.0).unwrap() - 6.0206).abs() < 0.0001);
        assert_eq!(ctcss_gain_delta(100.0), Some(12.0));
        assert_eq!(ctcss_gain_delta(0.0), None);
    }

    #[test]
    fn replay_refuses_to_fit_missing_clipped_or_nonfinite_samples() {
        assert_eq!(fit_dtmf(&[0.0; 960], &['1'], 0.0), None);
        assert_eq!(fit_dtmf(&[1.0; 960], &['1'], 0.0), None);
        assert_eq!(fit_dtmf(&[f32::NAN; 960], &['1'], 0.0), None);
        assert_eq!(fit_dtmf(&[0.5; 960], &[], 0.0), None);
    }
}

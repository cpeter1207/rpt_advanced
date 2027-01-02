//! Level decisions from bounded observations, outside the serial audio callback.

use crate::status_meter::{SpeechCapture, SpeechLevels};
use rpt_advanced_core::audio::DtmfDetector;

const SAFE_VOICE_PEAK_DBFS: f64 = -3.0;
const TARGET_VOICE_LUFS: f64 = -23.0;
const VOICE_AVERAGE_TOLERANCE: f64 = 6.0;
const TARGET_CTCSS_CODES: f64 = 2_400.0;

fn usable_voice(levels: SpeechLevels) -> Option<(f64, f64, f64)> {
    // Include the positive digital rail when native PCM uses signed 16-bit scaling.
    let peak = levels
        .peak_dbfs
        .filter(|value| value.is_finite() && *value < -0.001)?;
    let rms = levels.rms_dbfs.filter(|value| value.is_finite())?;
    Some((peak, rms, levels.lufs.filter(|value| value.is_finite())?))
}

fn voice_in_spec(peak: f64, lufs: f64) -> bool {
    peak <= SAFE_VOICE_PEAK_DBFS && (lufs - TARGET_VOICE_LUFS).abs() <= VOICE_AVERAGE_TOLERANCE
}

fn fit_voice_gain(source_peak: f64, source_lufs: f64) -> Option<f64> {
    let gain = (TARGET_VOICE_LUFS - source_lufs)
        .min(SAFE_VOICE_PEAK_DBFS - source_peak)
        .clamp(-30.0, 30.0);
    voice_in_spec(source_peak + gain, source_lufs + gain).then_some(gain)
}

/// Evidence for one continuous transmission. Accumulate window energy at a
/// common reference gain so refinements do not count the applied gain twice.
#[derive(Default)]
pub(crate) struct VoiceCalibration {
    pub(crate) levels: Option<SpeechLevels>,
    pub(crate) frames: u64,
    source_energy: f64,
    source_square_sum: f64,
    source_peak_dbfs: Option<f64>,
    pub(crate) trial_gain: Option<f64>,
    pub(crate) confirmed: Option<(f64, SpeechLevels)>,
    pub(crate) next_gain: Option<f64>,
    pub(crate) confirmable: bool,
    pub(crate) converged: bool,
}

impl VoiceCalibration {
    pub(crate) fn observe(&mut self, levels: SpeechLevels, frames: usize, configured_gain: f64) {
        let gain = self.trial_gain.unwrap_or(configured_gain);
        if let Some(peak) = levels.peak_dbfs.filter(|peak| peak.is_finite()) {
            let source = peak - gain;
            self.source_peak_dbfs = Some(
                self.source_peak_dbfs
                    .map_or(source, |prior| prior.max(source)),
            );
        }
        // Silence and short carrier tails cannot establish loudness. They can
        // disqualify the headroom of either the current or last confirmed gain.
        if frames != 0
            && levels.lufs.is_none()
            && levels.rms_dbfs.is_none_or(f64::is_finite)
            && levels.peak_dbfs.is_none_or(|peak| {
                peak.is_finite()
                    && peak <= SAFE_VOICE_PEAK_DBFS
                    && self
                        .confirmed
                        .is_none_or(|(prior, _)| peak + (prior - gain) <= SAFE_VOICE_PEAK_DBFS)
            })
        {
            if let (Some((prior, verified)), Some(peak)) =
                (&mut self.confirmed, self.source_peak_dbfs)
            {
                verified.peak_dbfs = Some(peak + *prior);
                if self.confirmable {
                    self.levels = Some(*verified);
                }
            }
            return;
        }
        let was_confirmable = self.confirmable;
        self.levels = Some(levels);
        self.confirmed = None;
        self.confirmable = false;
        self.converged = false;
        self.next_gain = None;
        let Some((peak, rms, lufs)) = usable_voice(levels).filter(|_| frames != 0) else {
            return;
        };
        let source_peak = self.source_peak_dbfs.expect("measured window peak");
        self.source_energy += 10_f64.powf((lufs - gain) / 10.0) * frames as f64;
        self.source_square_sum += 10_f64.powf((rms - gain) / 10.0) * frames as f64;
        self.frames += frames as u64;
        let source_lufs = 10.0 * (self.source_energy / self.frames as f64).log10();
        let integrated = SpeechLevels {
            peak_dbfs: Some(source_peak + gain),
            rms_dbfs: Some(10.0 * (self.source_square_sum / self.frames as f64).log10() + gain),
            lufs: Some(source_lufs + gain),
        };
        self.levels = Some(integrated);
        // The end of an in-range talk may contain a quieter final word. It
        // contributes to the whole observation and must retain peak headroom.
        // The first measurement of a new gain must qualify on its own.
        let verified_gain =
            voice_in_spec(peak, lufs) || (was_confirmable && frames < SpeechCapture::WINDOW_FRAMES);
        self.confirmable = verified_gain && voice_in_spec(source_peak + gain, source_lufs + gain);
        self.confirmed = self.confirmable.then_some((gain, integrated));
        if let Some(target) = fit_voice_gain(source_peak, source_lufs) {
            // Tighten from one loudness unit for the first complete window to
            // the console gain control's 0.1 dB resolution with more speech.
            let resolution =
                (SpeechCapture::WINDOW_FRAMES as f64 / self.frames as f64).clamp(0.1, 1.0);
            self.converged = self.confirmable && (target - gain).abs() <= resolution;
            if target != gain && !self.converged && (!self.confirmable || was_confirmable) {
                self.next_gain = Some(target);
            }
        }
    }

    /// A window queued during native staging may belong to either gain. It
    /// cannot establish a measurement. Keep the last confirmation only if the
    /// observed levels support it under either interpretation.
    pub(crate) fn check_retiring_window(
        &mut self,
        levels: SpeechLevels,
        frames: usize,
        old_gain: f64,
    ) {
        let Some((confirmed, _)) = self.confirmed else {
            return;
        };
        let safe = frames != 0
            && [old_gain, self.trial_gain.unwrap_or(old_gain)]
                .into_iter()
                .all(|gain| {
                    let delta = confirmed - gain;
                    if levels.lufs.is_some() {
                        usable_voice(levels).is_some_and(|(peak, _, lufs)| {
                            voice_in_spec(peak + delta, lufs + delta)
                        })
                    } else {
                        levels.rms_dbfs.is_none_or(f64::is_finite)
                            && levels.peak_dbfs.is_none_or(|peak| {
                                peak.is_finite()
                                    && peak < -0.001
                                    && peak + delta <= SAFE_VOICE_PEAK_DBFS
                            })
                    }
                });
        if !safe {
            self.confirmed = None;
        }
    }

    /// Only PCM observed after activating this gain may confirm the trial.
    pub(crate) fn begin_trial(&mut self, gain: f64) {
        self.trial_gain = Some(gain);
        self.levels = None;
        self.confirmable = false;
        self.converged = false;
        self.next_gain = None;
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
pub(crate) fn fit_dtmf(
    samples: &[f32],
    carrier_ends: &[usize],
    expected: &[char],
    current_gain: f64,
) -> Option<f64> {
    let peak = dtmf_peak(samples, expected)?;
    let upper = (20.0 * (0.9 / peak).log10()).min(30.0);
    let base = current_gain.min(upper).max(-30.0);
    let mut levels: Vec<_> = (-5..=5)
        .map(|step| f64::from(step * 6))
        .filter(|gain| *gain <= upper)
        .collect();
    levels.push(base);
    // A transient can put the safe ceiling between two 6 dB trials.
    levels.push(upper);
    levels.sort_by(|left, right| (left - base).abs().total_cmp(&(right - base).abs()));
    levels.dedup();
    let mut scratch = [0.0_f32; 960];
    let mut decodes = |gain| decodes_at_gain(samples, carrier_ends, expected, gain, &mut scratch);
    let mut passing = None;
    for gain in levels {
        if decodes(gain)? {
            passing = Some(gain);
            break;
        }
    }
    let gain = passing?;
    // Prefer a nearby detector level that also decodes with variation in applied gain.
    for candidate in [gain, (gain + 3.0).min(upper), (gain - 3.0).max(-30.0)] {
        if candidate + 1.5 <= upper
            && candidate - 1.5 >= -30.0
            && decodes(candidate - 1.5)?
            && decodes(candidate)?
            && decodes(candidate + 1.5)?
        {
            return Some(candidate);
        }
    }
    Some(gain)
}

fn decodes_at_gain(
    samples: &[f32],
    carrier_ends: &[usize],
    expected: &[char],
    gain: f64,
    scratch: &mut [f32],
) -> Option<bool> {
    let mut detector = DtmfDetector::new(false).ok()?;
    let multiplier = 10.0_f64.powf(gain / 20.0) as f32;
    let mut next = expected.iter();
    let mut exact = true;
    let mut start = 0;
    for end in carrier_ends.iter().copied().chain([samples.len()]) {
        for input in samples.get(start..end)?.chunks(scratch.len()) {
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
        if !exact {
            return Some(false);
        }
        start = end;
    }
    Some(next.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DTMF_RATE: f64 = 48_000.0;

    #[test]
    fn voice_fit_targets_gated_loudness_with_peak_headroom_and_gain_bounds() {
        assert_eq!(fit_voice_gain(-18.0, -27.0), Some(4.0));
        assert_eq!(fit_voice_gain(-4.0, -27.0), Some(1.0));
        assert_eq!(fit_voice_gain(-6.0, -19.0), Some(-4.0));
        assert_eq!(fit_voice_gain(-11.0, -39.0), None);
        assert_eq!(fit_voice_gain(-65.0, -74.0), None);
        assert_eq!(fit_voice_gain(27.5, 4.5), None);
    }

    #[test]
    fn voice_refines_from_gain_normalized_energy_and_only_confirms_measured_windows() {
        let window = |peak, lufs| SpeechLevels {
            peak_dbfs: Some(peak),
            rms_dbfs: Some(lufs),
            lufs: Some(lufs),
        };
        let mut voice = VoiceCalibration::default();
        voice.observe(window(-26.0, -33.0), 144_000, 0.0);
        assert!(!voice.confirmable);
        let gain = voice.next_gain.unwrap();
        assert!((gain - 10.0).abs() < 1e-9);
        voice.begin_trial(gain);
        assert!(voice.levels.is_none());
        assert!(!voice.confirmable);
        voice.observe(window(-16.0, -23.0), 144_000, 0.0);
        assert!(voice.converged);
        assert!(voice.next_gain.is_none());
        voice.observe(window(-10.0, -17.0), 72_000, 0.0);
        assert!(voice.confirmable);
        let expected = 10.0 - 10.0 * ((4.0 + 10_f64.powf(0.6)) / 5.0).log10();
        assert!((voice.next_gain.unwrap() - expected).abs() < 1e-9);
        for invalid in [
            window(0.0, -23.0),
            window(f64::NAN, -23.0),
            window(-6.0, f64::NAN),
        ] {
            voice.observe(invalid, 144_000, 0.0);
            assert!(!voice.confirmable);
            assert!(!voice.converged);
            assert!(voice.next_gain.is_none());
        }
        assert_eq!(voice.frames, 360_000);
    }

    #[test]
    fn voice_integrates_a_quiet_last_word_and_refines_sub_decibel_errors() {
        let level = |lufs| SpeechLevels {
            peak_dbfs: Some(-12.0),
            rms_dbfs: Some(lufs - 1.0),
            lufs: Some(lufs),
        };
        let mut steady = VoiceCalibration::default();
        for _ in 0..10 {
            steady.observe(level(-23.0), 144_000, 0.0);
        }
        steady.observe(level(-32.0), 24_000, 0.0);
        let (gain, integrated) = steady.confirmed.unwrap();
        assert_eq!(gain, 0.0);
        let expected = -23.0 + 10.0 * ((30.0 + 0.5 * 10_f64.powf(-0.9)) / 30.5).log10();
        assert!((integrated.lufs.unwrap() - expected).abs() < 1e-9);
        assert!((integrated.rms_dbfs.unwrap() - (expected - 1.0)).abs() < 1e-9);
        assert_eq!(integrated.peak_dbfs, Some(-12.0));
        let mut fine = VoiceCalibration::default();
        fine.observe(level(-23.3), 144_000, 0.0);
        assert!(fine.converged);
        for _ in 0..3 {
            fine.observe(level(-23.3), 144_000, 0.0);
        }
        assert!(!fine.converged);
        let refined = fine.next_gain.unwrap();
        assert!((refined - 0.3).abs() < 1e-9);
        fine.begin_trial(refined);
        fine.observe(level(-23.0), 144_000, 0.0);
        assert!(fine.converged);
    }

    #[test]
    fn ctcss_adjustment_uses_decoder_peak_and_bounds_each_feedback_step() {
        assert_eq!(ctcss_gain_delta(2_400.0), Some(0.0));
        assert!((ctcss_gain_delta(1_200.0).unwrap() - 6.0206).abs() < 0.0001);
        assert_eq!(ctcss_gain_delta(100.0), Some(12.0));
        assert_eq!(ctcss_gain_delta(0.0), None);
        assert_eq!(ctcss_gain_delta(f64::INFINITY), None);
    }

    #[test]
    fn replay_refuses_to_fit_missing_clipped_or_nonfinite_samples() {
        assert_eq!(fit_dtmf(&[], &[], &['1'], 0.0), None);
        assert_eq!(fit_dtmf(&[0.0; 960], &[], &['1'], 0.0), None);
        assert_eq!(fit_dtmf(&[1.0; 960], &[], &['1'], 0.0), None);
        assert_eq!(fit_dtmf(&[f32::NAN; 960], &[], &['1'], 0.0), None);
        assert_eq!(fit_dtmf(&[0.5; 960], &[], &[], 0.0), None);
        assert_eq!(
            fit_dtmf(&vec![0.2; 48_000 * 12 + 1], &[], &['1'], 0.0),
            None
        );
        assert_eq!(fit_dtmf(&[0.5; 960], &[], &['1'; 17], 0.0), None);
    }

    #[test]
    fn dtmf_replay_completes_each_digit_on_its_captured_carrier_drop() {
        let tone = single_dtmf_tone(0.031);
        let samples = [tone.as_slice(), tone.as_slice()].concat();
        assert_eq!(fit_dtmf(&samples, &[], &['1', '1'], 0.0), None);
        assert!(fit_dtmf(&samples, &[tone.len()], &['1', '1'], 0.0).is_some());
        assert_eq!(fit_dtmf(&tone, &[], &['2'], 0.0), None);
    }

    #[test]
    fn commissioning_dtmf_replay_rejects_invalid_captured_carrier_boundaries() {
        let tone = single_dtmf_tone(0.031);
        assert!(fit_dtmf(&tone, &[tone.len()], &['1'], 0.0).is_some());
        assert_eq!(fit_dtmf(&tone, &[tone.len() + 1], &['1'], 0.0), None);
        assert_eq!(
            fit_dtmf(&tone, &[tone.len() / 2, tone.len() / 4], &['1'], 0.0),
            None
        );
    }

    fn single_dtmf_tone(level: f32) -> Vec<f32> {
        (0..4_800)
            .map(|index| {
                let phase = std::f32::consts::TAU * index as f32 / 48_000.0;
                level * ((phase * 697.0).sin() + (phase * 1209.0).sin())
            })
            .collect()
    }

    #[test]
    fn dtmf_fit_uses_safe_gain_between_steps_after_a_loud_key_up() {
        let mut samples = vec![0.0; 4_800];
        samples[0] = 0.5;
        for (low, high) in [
            (697.0, 1209.0),
            (697.0, 1633.0),
            (941.0, 1633.0),
            (941.0, 1209.0),
        ] {
            samples.extend((0..5_760).map(|frame| {
                let phase = frame as f32 * std::f32::consts::TAU / 48_000.0;
                0.004 * ((low * phase).sin() + (high * phase).sin())
            }));
            samples.resize(samples.len() + 4_800, 0.0);
        }
        let expected = ['1', 'A', 'D', '*'];
        let mut scratch = [0.0; 960];
        let mut exact = |gain| decodes_at_gain(&samples, &[], &expected, gain, &mut scratch);
        assert_eq!(exact(0.0), Some(false));
        let fitted = fit_dtmf(&samples, &[], &expected, 0.0).unwrap();
        assert!(fitted > 0.0 && fitted < 6.0);
        assert!(0.5 * 10.0_f64.powf(fitted / 20.0) <= 0.9 + f64::EPSILON);
        assert_eq!(exact(fitted), Some(true));
    }

    #[test]
    fn dtmf_fit_obeys_headroom_and_retains_a_valid_gain_without_nearby_margin() {
        let strong = single_dtmf_tone(0.47);
        let peak = f64::from(
            strong
                .iter()
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs())),
        );
        let gain = fit_dtmf(&strong, &[], &['1'], 0.0).unwrap();
        assert!(peak * 10.0_f64.powf((gain + 1.5) / 20.0) <= 0.9);
        assert_eq!(fit_dtmf(&strong, &[], &['1'], -30.0), Some(-27.0));

        // A loud onset transient constrains headroom, but the following tone
        // is weak enough that a lower candidate would lose the observed key.
        let mut quiet = vec![0.0; 960];
        quiet[0] = 0.89;
        quiet.extend(single_dtmf_tone(0.006));
        assert_eq!(fit_dtmf(&quiet, &[], &['1'], 0.0), Some(0.0));
    }

    #[test]
    fn commissioning_dtmf_gain_margin_rejects_a_second_digit_admitted_at_higher_gain() {
        for (interference, midpoint_exact) in [(0.0035, true), (0.0039, false)] {
            let mut samples = single_dtmf_tone(0.0057);
            samples.resize(samples.len() + 4_800, 0.0);
            samples.extend((0..4_800).map(|i| {
                let phase = std::f64::consts::TAU * f64::from(i) / DTMF_RATE;
                (interference * ((phase * 697.0).sin() + (phase * 1336.0).sin())) as f32
            }));
            let mut scratch = [0.0; 960];
            let mut exact = |gain, expected: &[char]| {
                decodes_at_gain(&samples, &[], expected, gain, &mut scratch)
            };
            assert_eq!(exact(-1.5, &['1']), Some(false));
            assert_eq!(exact(1.5, &['1']), Some(true));
            assert_eq!(exact(3.0, &['1']), Some(midpoint_exact));
            assert_eq!(exact(4.5, &['1', '2']), Some(true));
            assert_eq!(fit_dtmf(&samples, &[], &['1'], 0.0), Some(0.0));
        }
    }
}

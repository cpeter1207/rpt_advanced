//! Level decisions from bounded observations, outside the serial audio callback.

use crate::status_meter::{SpeechCapture, SpeechLevels};
use rpt_advanced_core::audio::DtmfDetector;

const SAFE_VOICE_PEAK_DBFS: f64 = -3.0;
const TARGET_VOICE_LUFS: f64 = -23.0;
const VOICE_AVERAGE_TOLERANCE: f64 = 6.0;
const TARGET_CTCSS_CODES: f64 = 2_400.0;
const DTMF_RATE: f64 = 48_000.0;
const DTMF_WINDOW: usize = 1_920;
const DTMF_FREQUENCIES: [f64; 8] = [697.0, 770.0, 852.0, 941.0, 1209.0, 1336.0, 1477.0, 1633.0];
const DTMF_KEYS: &[u8; 16] = b"123A456B789C*0#D";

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

pub(crate) struct DtmfCalibration {
    /// A clear recommendation. None preserves the currently selected mode.
    pub(crate) deemphasis: Option<bool>,
    /// Detector-only gain fitted to the waveform in the resulting mode.
    pub(crate) gain_db: f64,
}

/// Compare the same unfiltered DTMF capture with and without receiver de-emphasis.
pub(crate) fn calibrate_dtmf(
    samples: &[f32],
    carrier_ends: &[usize],
    expected: &[char],
    current_gain: f64,
    current_deemphasis: bool,
    corner_hz: f64,
) -> Option<DtmfCalibration> {
    dtmf_peak(samples, expected)?;
    let filtered = deemphasized_pcm(samples, carrier_ends, corner_hz);
    let preferred = filtered
        .as_deref()
        .and_then(|filtered| prefer_deemphasis(samples, filtered, carrier_ends, expected));
    let fit = |enabled, deemphasis| {
        let input = if enabled {
            filtered.as_deref()?
        } else {
            samples
        };
        let gain_db = fit_dtmf(input, carrier_ends, expected, current_gain)?;
        Some(DtmfCalibration {
            deemphasis,
            gain_db,
        })
    };
    if let Some(enabled) = preferred {
        let result = fit(enabled, Some(enabled));
        if result.is_some() || enabled == current_deemphasis {
            return result;
        }
    }
    fit(current_deemphasis, None)
}

fn deemphasized_pcm(samples: &[f32], carrier_ends: &[usize], corner_hz: f64) -> Option<Vec<f32>> {
    if !(0.0..DTMF_RATE / 2.0).contains(&corner_hz) || corner_hz == 0.0 {
        return None;
    }
    // Match the released USBRadioPlus one-pole biquad, normalized at 1 kHz.
    let pole = (-std::f64::consts::TAU * corner_hz / DTMF_RATE).exp();
    let reference = std::f64::consts::TAU * 1_000.0 / DTMF_RATE;
    let numerator = (1.0 + pole * pole - 2.0 * pole * reference.cos()).sqrt() as f32;
    let pole = pole as f32;
    let mut output = Vec::with_capacity(samples.len());
    let mut start = 0;
    for end in carrier_ends.iter().copied().chain([samples.len()]) {
        let mut state = 0.0;
        for &sample in samples.get(start..end)? {
            state = numerator * sample + pole * state;
            output.push(state);
        }
        start = end;
    }
    Some(output)
}

#[derive(Clone, Copy)]
struct DtmfTone {
    offset: usize,
    low_power: f64,
    high_power: f64,
}

fn prefer_deemphasis(
    samples: &[f32],
    filtered: &[f32],
    carrier_ends: &[usize],
    expected: &[char],
) -> Option<bool> {
    let expected_keys = expected.iter().try_fold(0_u16, |mask, &digit| {
        let index = DTMF_KEYS.iter().position(|&key| char::from(key) == digit)?;
        Some(mask | 1 << index)
    })?;
    let count = expected_keys.count_ones();
    if count < 3 {
        return None;
    }

    let weights: [f64; DTMF_WINDOW] = std::array::from_fn(|i| {
        0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / DTMF_WINDOW as f64).cos()
    });
    let coefficients = DTMF_FREQUENCIES
        .map(|frequency| 2.0 * (std::f64::consts::TAU * frequency / DTMF_RATE).cos());
    let mut tones: [Option<DtmfTone>; 16] = [None; 16];
    let mut start = 0;
    for end in carrier_ends.iter().copied().chain([samples.len()]) {
        let hop = DTMF_WINDOW / 2;
        for (window, block) in samples
            .get(start..end)?
            .windows(DTMF_WINDOW)
            .step_by(hop)
            .enumerate()
        {
            let (bands, mean_square) = dtmf_bands(block, &weights, &coefficients);
            let (Some(row), Some(column)) =
                (dominant_band(&bands[..4]), dominant_band(&bands[4..]))
            else {
                continue;
            };
            let index = row * 4 + column;
            let low_power = bands[row];
            let high_power = bands[4 + column];
            if expected_keys & (1 << index) == 0 || low_power + high_power < 0.85 * mean_square {
                continue;
            }
            if tones[index].is_none_or(|prior| {
                low_power.min(high_power) > prior.low_power.min(prior.high_power)
            }) {
                tones[index] = Some(DtmfTone {
                    offset: start + window * hop,
                    low_power,
                    high_power,
                });
            }
        }
        start = end;
    }

    let mut total_twist = 0.0;
    let (mut before_min, mut before_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut after_min, mut after_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for (index, tone) in tones.into_iter().enumerate() {
        if expected_keys & (1 << index) == 0 {
            continue;
        }
        let tone = tone?;
        let (corrected, _) = dtmf_bands(
            filtered.get(tone.offset..tone.offset + DTMF_WINDOW)?,
            &weights,
            &coefficients,
        );
        let before = twist_db(tone.low_power, tone.high_power)?;
        let after = twist_db(corrected[index / 4], corrected[4 + index % 4])?;
        total_twist += before;
        before_min = before_min.min(before);
        before_max = before_max.max(before);
        after_min = after_min.min(after);
        after_max = after_max.max(after);
    }
    // An encoder's common high-band twist cancels out of the spread. The
    // receiver filter should remove a frequency-dependent spread to justify ON.
    let before_spread = before_max - before_min;
    let after_spread = after_max - after_min;
    const CONSISTENT_TWIST_SPREAD_DB: f64 = 1.5;
    const CLEAR_SPREAD_ADVANTAGE_DB: f64 = 1.5;
    if before_max <= -1.5
        || (before_spread <= CONSISTENT_TWIST_SPREAD_DB
            && after_spread - before_spread >= CLEAR_SPREAD_ADVANTAGE_DB)
    {
        Some(false)
    } else if total_twist / f64::from(count) >= 1.0
        && after_spread <= CONSISTENT_TWIST_SPREAD_DB
        && before_spread - after_spread >= CLEAR_SPREAD_ADVANTAGE_DB
    {
        Some(true)
    } else {
        None
    }
}

fn twist_db(low_power: f64, high_power: f64) -> Option<f64> {
    let twist = 10.0 * (high_power / low_power).log10();
    if twist.is_finite() { Some(twist) } else { None }
}

fn dominant_band(bands: &[f64]) -> Option<usize> {
    let (index, &peak) = bands
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.total_cmp(b))?;
    (peak > 0.0
        && bands
            .iter()
            .enumerate()
            .all(|(other, power)| other == index || 4.0 * power <= peak))
    .then_some(index)
}

fn dtmf_bands(
    samples: &[f32],
    weights: &[f64; DTMF_WINDOW],
    coefficients: &[f64; 8],
) -> ([f64; 8], f64) {
    let mut previous = [0.0; 8];
    let mut older = [0.0; 8];
    let mut square_sum = 0.0;
    for (&sample, &weight) in samples.iter().zip(weights) {
        let sample = f64::from(sample);
        let weighted = sample * weight;
        square_sum += sample * weighted;
        for bin in 0..8 {
            let next = weighted + coefficients[bin] * previous[bin] - older[bin];
            older[bin] = previous[bin];
            previous[bin] = next;
        }
    }
    let weight_sum = DTMF_WINDOW as f64 / 2.0;
    let bands = std::array::from_fn(|bin| {
        let power = previous[bin].powi(2) + older[bin].powi(2)
            - coefficients[bin] * previous[bin] * older[bin];
        2.0 * power.max(0.0) / weight_sum.powi(2)
    });
    (bands, square_sum / weight_sum)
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

    #[test]
    fn commissioning_dtmf_twist_requires_measurable_power_in_both_bands() {
        assert_eq!(twist_db(0.0, 0.0), None);
        assert_eq!(twist_db(0.0, 0.25), None);
        assert_eq!(twist_db(0.25, 0.0), None);
        assert_eq!(twist_db(0.25, 0.25), Some(0.0));
        assert!((twist_db(0.0625, 0.25).unwrap() - 6.0206).abs() < 0.0001);
    }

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

    const PROBE: [char; 4] = ['1', 'A', 'D', '*'];
    const CORNER_HZ: f64 = 300.0;

    fn calibration_sequence(emphasis: f64, level: f64, twist_db: f64) -> Vec<f32> {
        let pole = (-std::f64::consts::TAU * CORNER_HZ / 48_000.0).exp();
        let response = |hz: f64| {
            let phase = std::f64::consts::TAU * hz / 48_000.0;
            ((1.0 - pole).powi(2) + 4.0 * pole * (phase / 2.0).sin().powi(2)).sqrt()
        };
        let high_gain = 10.0_f64.powf(twist_db / 20.0);
        let mut output = Vec::new();
        for (low, high) in [
            (697.0, 1209.0),
            (697.0, 1633.0),
            (941.0, 1633.0),
            (941.0, 1209.0),
        ] {
            let scale = |hz| level * (response(hz) / response(1_000.0)).powf(emphasis);
            output.extend((0..6_000).map(|i| {
                let phase = std::f64::consts::TAU * f64::from(i) / 48_000.0;
                (scale(low) * (phase * low).sin() + high_gain * scale(high) * (phase * high).sin())
                    as f32
            }));
            output.resize(output.len() + 4_800, 0.0);
        }
        output
    }

    #[test]
    fn dtmf_emphasis_selects_on_for_preemphasized_pcm_and_fits_the_gain() {
        for twist_db in [0.0, 3.0] {
            let samples = calibration_sequence(1.0, 0.001, twist_db);
            let result = calibrate_dtmf(&samples, &[], &PROBE, 0.0, false, CORNER_HZ).unwrap();
            assert_eq!(
                result.deemphasis,
                Some(true),
                "{twist_db} dB transmitter twist"
            );
            assert!(result.gain_db > 0.0);
        }
    }

    #[test]
    fn dtmf_emphasis_selects_off_for_already_balanced_pcm() {
        for emphasis in [0.0, -1.0] {
            let samples = calibration_sequence(emphasis, 0.08, 0.0);
            let result = calibrate_dtmf(&samples, &[], &PROBE, 0.0, true, CORNER_HZ).unwrap();
            assert_eq!(result.deemphasis, Some(false));
        }
    }

    #[test]
    fn dtmf_emphasis_selects_off_for_common_transmitter_twist() {
        let samples = calibration_sequence(0.0, 0.08, 3.0);
        let result = calibrate_dtmf(&samples, &[], &PROBE, 0.0, true, CORNER_HZ).unwrap();
        assert_eq!(result.deemphasis, Some(false));
    }

    #[test]
    fn dtmf_emphasis_preserves_the_current_mode_if_the_preferred_mode_cannot_decode() {
        let samples = calibration_sequence(0.0, 0.08, 5.0);
        let filtered = deemphasized_pcm(&samples, &[], CORNER_HZ).unwrap();
        assert_eq!(
            prefer_deemphasis(&samples, &filtered, &[], &PROBE),
            Some(false)
        );
        assert!(fit_dtmf(&samples, &[], &PROBE, 0.0).is_none());
        assert!(calibrate_dtmf(&samples, &[], &PROBE, 0.0, false, CORNER_HZ).is_none());
        let result = calibrate_dtmf(&samples, &[], &PROBE, 0.0, true, CORNER_HZ).unwrap();
        assert_eq!(result.deemphasis, None);
    }

    #[test]
    fn dtmf_emphasis_preserves_each_current_mode_when_measured_twist_is_ambiguous() {
        let samples = calibration_sequence(0.5, 0.08, 0.0);
        for enabled in [false, true] {
            let result = calibrate_dtmf(&samples, &[], &PROBE, 0.0, enabled, CORNER_HZ).unwrap();
            assert_eq!(result.deemphasis, None);
        }
    }

    #[test]
    fn dtmf_emphasis_requires_the_exact_sequence_and_an_unclipped_capture() {
        let mut samples = calibration_sequence(1.0, 0.08, 0.0);
        let wrong_order = ['A', '1', 'D', '*'];
        assert!(calibrate_dtmf(&samples, &[], &wrong_order, 0.0, false, CORNER_HZ).is_none());
        assert!(calibrate_dtmf(&samples, &[], &PROBE[1..], 0.0, false, CORNER_HZ).is_none());
        samples[0] = 1.0;
        assert!(calibrate_dtmf(&samples, &[], &PROBE, 0.0, false, CORNER_HZ).is_none());
    }

    #[test]
    fn dtmf_uses_replay_without_changing_filter_for_insufficient_or_inconclusive_tilt() {
        let samples = calibration_sequence(0.0, 0.08, 3.0);
        let short =
            calibrate_dtmf(&samples[..21_600], &[], &PROBE[..2], 0.0, false, CORNER_HZ).unwrap();
        assert_eq!(short.deemphasis, None);

        let wide_corner = calibrate_dtmf(&samples, &[], &PROBE, 0.0, false, 5_000.0).unwrap();
        assert_eq!(wide_corner.deemphasis, None);

        let weak_high_group = calibration_sequence(1.0, 0.08, -6.0);
        let filtered = deemphasized_pcm(&weak_high_group, &[], CORNER_HZ).unwrap();
        assert_eq!(
            prefer_deemphasis(&weak_high_group, &filtered, &[], &PROBE),
            None
        );
    }

    #[test]
    fn dtmf_refuses_invalid_filter_corners_without_discarding_valid_raw_replay() {
        let samples = calibration_sequence(0.0, 0.08, 0.0);
        for corner in [0.0, DTMF_RATE / 2.0, f64::NAN] {
            let raw = calibrate_dtmf(&samples, &[], &PROBE, 0.0, false, corner).unwrap();
            assert_eq!(raw.deemphasis, None);
            assert!(calibrate_dtmf(&samples, &[], &PROBE, 0.0, true, corner).is_none());
        }
    }

    #[test]
    fn dtmf_band_measurement_preserves_individual_tone_levels() {
        let samples: [f32; DTMF_WINDOW] = std::array::from_fn(|i| {
            let phase = std::f64::consts::TAU * i as f64 / DTMF_RATE;
            (0.10 * (phase * 697.0).sin() + 0.025 * (phase * 1633.0).sin()) as f32
        });
        let weights = std::array::from_fn(|i| {
            0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / DTMF_WINDOW as f64).cos()
        });
        let coefficients = DTMF_FREQUENCIES
            .map(|frequency| 2.0 * (std::f64::consts::TAU * frequency / DTMF_RATE).cos());
        let (bands, _) = dtmf_bands(&samples, &weights, &coefficients);
        assert!(((2.0 * bands[0]).sqrt() - 0.10).abs() < 0.001);
        assert!(((2.0 * bands[7]).sqrt() - 0.025).abs() < 0.001);
    }

    #[test]
    fn dtmf_deemphasis_replay_has_unity_gain_at_the_reference_frequency() {
        let samples: Vec<_> = (0..4_800)
            .map(|i| (std::f64::consts::TAU * f64::from(i) / 48.0).sin() as f32 * 0.25)
            .collect();
        for corner in [100.0, CORNER_HZ, 900.0] {
            let filtered = deemphasized_pcm(&samples, &[], corner).unwrap();
            let energy = |pcm: &[f32]| {
                pcm[480..]
                    .iter()
                    .map(|v| f64::from(*v).powi(2))
                    .sum::<f64>()
            };
            assert!((energy(&filtered) / energy(&samples) - 1.0).abs() < 0.001);
        }
    }
}

//! Estimate receiver noise shape without retaining its PCM or changing the audio path.

use crate::commissioning::ReceiverNoise;

// These are exact bins of a 20 ms native PCM block. The higher band includes
// frequencies above the usual speaker-audio passband. A single tone or hum is
// not enough to classify the input as receiver noise.
const FREQUENCIES_HZ: [f32; 8] = [
    850.0, 1050.0, 1250.0, 1450.0, 3000.0, 3400.0, 3800.0, 4200.0,
];
const RATE_HZ: f32 = 48_000.0;
const BLOCK: usize = 960;
pub(crate) const DEEMPHASIS_CORNER_HZ: f64 = 300.0;

#[derive(Clone, Copy)]
struct Bin {
    coefficient: f32,
    inverse_power: f64,
    recent: [f32; 2],
    energy: f64,
}

pub(crate) struct NoiseSpectrum {
    bins: [Bin; FREQUENCIES_HZ.len()],
    window: [f32; BLOCK],
    frames: usize,
    energy: f64,
}

impl NoiseSpectrum {
    pub(crate) fn new() -> Self {
        let pole = (-std::f64::consts::TAU * DEEMPHASIS_CORNER_HZ / f64::from(RATE_HZ)).exp();
        Self {
            bins: FREQUENCIES_HZ.map(|frequency| {
                let cosine = (std::f64::consts::TAU * f64::from(frequency / RATE_HZ)).cos();
                Bin {
                    coefficient: (2.0 * cosine) as f32,
                    // Undo the native one-pole de-emphasis in this bin's power.
                    // Its common normalization at 1 kHz cancels in the ratio.
                    inverse_power: 1.0 + pole * pole - 2.0 * pole * cosine,
                    recent: [0.0; 2],
                    energy: 0.0,
                }
            }),
            window: std::array::from_fn(|index| {
                0.5 - 0.5 * (std::f32::consts::TAU * index as f32 / BLOCK as f32).cos()
            }),
            frames: 0,
            energy: 0.0,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.frames = 0;
        self.energy = 0.0;
        for bin in &mut self.bins {
            bin.recent = [0.0; 2];
            bin.energy = 0.0;
        }
    }

    pub(crate) fn observe(&mut self, sample: f32) {
        self.energy += f64::from(sample) * f64::from(sample);
        let sample = sample * self.window[self.frames % BLOCK];
        self.frames += 1;
        for bin in &mut self.bins {
            let [previous, older] = bin.recent;
            bin.recent = [sample + bin.coefficient * previous - older, previous];
            if self.frames % BLOCK == 0 {
                let [latest, previous] = bin.recent;
                bin.energy += f64::from(
                    latest * latest + previous * previous - bin.coefficient * latest * previous,
                );
                bin.recent = [0.0; 2];
            }
        }
    }

    pub(crate) fn classify(&self) -> Option<ReceiverNoise> {
        if self.frames < 25 * BLOCK || !self.energy.is_finite() {
            return None;
        }
        // 0.001 FS RMS is -60 dBFS. Avoid inferring a filter from mute leakage.
        if self.energy / (self.frames as f64) < 0.000_001 {
            return Some(ReceiverNoise::Silence);
        }
        let powers = self.bins.map(|bin| bin.energy * bin.inverse_power);
        let low_energy = powers[..4].iter().sum::<f64>();
        let high_energy = powers[4..].iter().sum::<f64>();
        if low_energy <= 0.0 || powers[..4].iter().any(|power| *power > 0.7 * low_energy) {
            return None;
        }
        // Leave a gap between the two hypotheses for ambiguous audio paths.
        let ratio = high_energy / low_energy;
        if ratio <= 0.16 {
            Some(ReceiverNoise::Filtered)
        } else if ratio >= 0.35 {
            Some(ReceiverNoise::Broadband)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commissioning_noise_distinguishes_mute_filtered_noise_and_a_broad_path() {
        let mut spectrum = NoiseSpectrum::new();
        for sample in [0.0; 25 * BLOCK] {
            spectrum.observe(sample);
        }
        assert_eq!(spectrum.classify(), Some(ReceiverNoise::Silence));

        spectrum.clear();
        let mut state = 1u32;
        let mut native_output = 0.0;
        let mut double_filtered_output = 0.0;
        let pole = (-std::f32::consts::TAU * DEEMPHASIS_CORNER_HZ as f32 / RATE_HZ).exp();
        let reference = std::f32::consts::TAU * 1000.0 / RATE_HZ;
        let gain = (1.0 + pole * pole - 2.0 * pole * reference.cos()).sqrt();
        let mut broad = NoiseSpectrum::new();
        for _ in 0..100 * BLOCK {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let sample = ((state >> 8) as f32 / 16_777_216.0 - 0.5) * 0.25;
            native_output = pole * native_output + gain * sample;
            double_filtered_output = pole * double_filtered_output + gain * native_output;
            broad.observe(native_output);
            spectrum.observe(double_filtered_output);
        }
        assert_eq!(broad.classify(), Some(ReceiverNoise::Broadband));
        assert_eq!(spectrum.classify(), Some(ReceiverNoise::Filtered));
        spectrum.clear();
        for frame in 0..100 * BLOCK {
            spectrum.observe(0.1 * (std::f32::consts::TAU * 1050.0 * frame as f32 / RATE_HZ).sin());
        }
        assert_eq!(spectrum.classify(), None);
    }

    #[test]
    fn commissioning_noise_keeps_short_invalid_and_ambiguous_windows_inconclusive() {
        let mut spectrum = NoiseSpectrum::new();
        let amplitudes: [f32; FREQUENCIES_HZ.len()] = std::array::from_fn(|index| {
            let level = if index < 4 { 0.01 } else { 0.005 };
            (level / spectrum.bins[index].inverse_power.sqrt()) as f32
        });
        for frame in 0..25 * BLOCK {
            if frame == 10 * BLOCK {
                assert_eq!(spectrum.classify(), None);
            }
            let phase = std::f32::consts::TAU * frame as f32 / RATE_HZ;
            let sample = FREQUENCIES_HZ
                .iter()
                .zip(amplitudes)
                .map(|(hz, level)| level * (phase * hz).sin())
                .sum();
            spectrum.observe(sample);
        }
        assert_eq!(spectrum.classify(), None);

        spectrum.observe(f32::NAN);
        assert_eq!(spectrum.classify(), None);
        spectrum.clear();
        for _ in 0..25 * BLOCK {
            spectrum.observe(0.0);
        }
        assert_eq!(spectrum.classify(), Some(ReceiverNoise::Silence));
    }

    #[test]
    fn commissioning_noise_does_not_classify_energy_from_an_unfinished_block() {
        let mut spectrum = NoiseSpectrum::new();
        for _ in 0..25 * BLOCK {
            spectrum.observe(0.0);
        }
        assert_eq!(spectrum.classify(), Some(ReceiverNoise::Silence));

        spectrum.observe(0.5);
        assert_eq!(spectrum.classify(), None);
    }
}

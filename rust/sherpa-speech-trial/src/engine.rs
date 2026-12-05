//! The experimental Sherpa model owner. All calls run off the media callback.
use crate::{MediaError, fragments};
use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsKittenModelConfig,
    OfflineTtsModelConfig, OfflineTtsVitsModelConfig,
};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

static PHONEMIZER: Mutex<()> = Mutex::new(());

pub(super) struct Engine {
    tts: OfflineTts,
    rate: u32,
    language: String,
}

impl Engine {
    pub(super) fn load(model: &Path) -> Result<Self, MediaError> {
        let parent = model.parent().ok_or(MediaError::Unavailable)?;
        let tokens = parent.join("tokens.txt");
        let voices = parent.join("voices.bin");
        if !model.is_file() || !tokens.is_file() {
            return Err(MediaError::Unavailable);
        }
        let path = Some(model.to_str().ok_or(MediaError::InvalidRequest)?.to_owned());
        let tokens = Some(
            tokens
                .to_str()
                .ok_or(MediaError::InvalidRequest)?
                .to_owned(),
        );
        let mut config = OfflineTtsModelConfig {
            num_threads: 1,
            ..Default::default()
        };
        if voices.is_file() {
            config.kitten = OfflineTtsKittenModelConfig {
                model: path,
                tokens,
                voices: Some(
                    voices
                        .to_str()
                        .ok_or(MediaError::InvalidRequest)?
                        .to_owned(),
                ),
                ..Default::default()
            };
        } else {
            config.vits = OfflineTtsVitsModelConfig {
                model: path,
                tokens,
                ..Default::default()
            };
        }
        let tts = OfflineTts::create(&OfflineTtsConfig {
            model: config,
            max_num_sentences: 1,
            ..Default::default()
        })
        .ok_or(MediaError::ProcessFailed)?;
        let rate = u32::try_from(tts.sample_rate()).map_err(|_| MediaError::InvalidOutput)?;
        if !(8_000..=192_000).contains(&rate) {
            return Err(MediaError::InvalidOutput);
        }
        let language = tts.lang();
        let language = if language.is_empty() {
            "en-us".into()
        } else {
            language
        };
        Ok(Self {
            tts,
            rate,
            language,
        })
    }

    pub(super) fn rate(&self) -> u32 {
        self.rate
    }

    pub(super) fn sentence(
        &self,
        text: &str,
        speed: u32,
        stop: Arc<AtomicBool>,
    ) -> Result<Arc<[f32]>, MediaError> {
        let text = if self.language.starts_with("en") {
            fragments::transliterate(text)
        } else {
            text.into()
        };
        let codepoints: Vec<Vec<i32>> = {
            let _guard = loop {
                if stop.load(Ordering::Relaxed) {
                    return Err(MediaError::Cancelled);
                }
                match PHONEMIZER.try_lock() {
                    Ok(guard) => break guard,
                    Err(std::sync::TryLockError::WouldBlock) => {
                        std::thread::sleep(std::time::Duration::from_millis(1))
                    }
                    Err(std::sync::TryLockError::Poisoned(_)) => return Err(MediaError::Io),
                }
            };
            let phonemes = piper_phonemize::phonemize(&text, &self.language)
                .ok_or(MediaError::ProcessFailed)?;
            (0..phonemes.num_sentences())
                .filter_map(|i| phonemes.get_phonemes(i))
                .filter(|sentence| !sentence.is_empty())
                .collect()
        };
        if codepoints.is_empty() {
            return Err(MediaError::InvalidOutput);
        }
        if stop.load(Ordering::Relaxed) {
            return Err(MediaError::Cancelled);
        }
        let config = GenerationConfig {
            speed: speed as f32 / 100.0,
            silence_scale: 1.0,
            phoneme_codepoints: Some(codepoints),
            ..Default::default()
        };
        let cancel = Arc::clone(&stop);
        let audio = self
            .tts
            .generate_with_config(
                "",
                &config,
                Some(move |_: &[f32], _: f32| !cancel.load(Ordering::Relaxed)),
            )
            .ok_or(MediaError::ProcessFailed)?;
        if stop.load(Ordering::Relaxed) {
            return Err(MediaError::Cancelled);
        }
        finish_sentence(audio.samples(), self.rate)
    }
}

// Limit quiet edges, retaining the original consonants and internal pauses.
fn finish_sentence(samples: &[f32], rate: u32) -> Result<Arc<[f32]>, MediaError> {
    const QUIET: f32 = 0.003_162; // -50 dBFS
    if samples.iter().any(|sample| !sample.is_finite()) {
        return Err(MediaError::InvalidOutput);
    }
    let speech = |sample: &f32| sample.abs() >= QUIET;
    let first = samples
        .iter()
        .position(speech)
        .ok_or(MediaError::InvalidOutput)?;
    let last = samples
        .iter()
        .rposition(speech)
        .ok_or(MediaError::InvalidOutput)?;
    let guard = (rate * 35 / 1_000) as usize;
    let start = first.saturating_sub(guard);
    let end = samples.len().min(last + 1 + guard);
    let peak = samples[start..end]
        .iter()
        .fold(1.0_f32, |value, sample| value.max(sample.abs()));
    let mut clip: Vec<_> = samples[start..end]
        .iter()
        .map(|sample| sample / peak)
        .collect();
    let fade = ((rate / 1_000) as usize * 3).min(clip.len() / 2);
    if start != 0 {
        clip.iter_mut()
            .take(fade)
            .enumerate()
            .for_each(|(i, sample)| *sample *= i as f32 / fade as f32);
    }
    if end != samples.len() {
        clip.iter_mut()
            .rev()
            .take(fade)
            .enumerate()
            .for_each(|(i, sample)| *sample *= i as f32 / fade as f32);
    }
    Ok(clip.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_only_quiet_edges_and_preserves_sentence_body() {
        let mut original = vec![0.0; 24_000];
        original[6_000] = -2.0;
        original[14_000] = 1.4;
        let clip = finish_sentence(&original, 24_000).unwrap();
        let guard = 840;
        assert_eq!(clip.len(), 8_001 + 2 * guard);
        assert_eq!(clip[guard], -1.0);
        assert_eq!(clip[guard + 8_000], 0.7);
        assert_eq!(clip[guard + 7_000], 0.0);
        assert_eq!(
            finish_sentence(&[0.0, f32::NAN, 0.5], 24_000),
            Err(MediaError::InvalidOutput)
        );
    }
}

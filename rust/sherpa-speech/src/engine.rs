//! Sherpa's native inference and engine-specific pronunciation.
use crate::{lexicon::lexicalize, migration::Converted};
use piper_phonemize_sys as phonemizer;
use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsKittenModelConfig,
    OfflineTtsModelConfig, OfflineTtsVitsModelConfig,
};
use std::{
    cell::RefCell, ffi::CString, io, os::unix::ffi::OsStrExt, path::Path, ptr::NonNull, rc::Rc,
    sync::OnceLock,
};

pub(super) struct Engine {
    tts: OfflineTts,
    rate: u32,
    language: String,
    native_lexicon: bool,
}

impl Engine {
    pub(super) fn load(model: &Path) -> Option<Self> {
        let parent = model.parent()?;
        let tokens = parent.join("tokens.txt");
        let voices = parent.join("voices.bin");
        let lexicon = parent.join("lexicon.txt");
        let native = model.file_name()?.to_str()?.ends_with(".sherpa.onnx") && tokens.is_file();
        let migrated = if native {
            None
        } else {
            Some(Converted::new(model).ok()?)
        };
        let (model, tokens) = match &migrated {
            Some(model) => model.paths(),
            None => (model.to_str()?.into(), tokens.to_str()?.into()),
        };
        let mut config = OfflineTtsModelConfig {
            num_threads: 1,
            ..Default::default()
        };
        let dict = native && lexicon.is_file();
        if native && voices.is_file() {
            config.kitten = OfflineTtsKittenModelConfig {
                model: Some(model),
                tokens: Some(tokens),
                voices: Some(voices.to_str()?.into()),
                lexicon: dict.then(|| lexicon.to_string_lossy().into_owned()),
                ..Default::default()
            };
        } else {
            config.vits = OfflineTtsVitsModelConfig {
                model: Some(model),
                tokens: Some(tokens),
                lexicon: dict.then(|| lexicon.to_string_lossy().into_owned()),
                ..Default::default()
            };
        }
        let tts = OfflineTts::create(&OfflineTtsConfig {
            model: config,
            max_num_sentences: 1,
            ..Default::default()
        })?;
        let rate = u32::try_from(tts.sample_rate()).ok()?;
        if !(8_000..=192_000).contains(&rate) {
            return None;
        }
        let language = tts.lang();
        let language = if language.is_empty() {
            "en-us".into()
        } else {
            language
        };
        Some(Self {
            tts,
            rate,
            language,
            native_lexicon: dict,
        })
    }

    pub(super) fn rate(&self) -> u32 {
        self.rate
    }

    pub(super) fn generate(
        &self,
        text: &str,
        speed: u32,
        audio: impl FnMut(&[f32]) -> io::Result<()> + 'static,
    ) -> io::Result<bool> {
        let text = if self.language.starts_with("en") {
            lexicalize(text)
        } else {
            text.to_owned()
        };
        let speed = match speed {
            0..=87 => 0.8,
            88..=112 => 1.0,
            _ => 1.2,
        };
        let codepoints = if self.native_lexicon {
            None
        } else {
            let codes = phonemes(&text, &self.language)
                .ok_or_else(|| io::Error::other("phonemization failed"))?;
            if codes.is_empty() {
                return Ok(false);
            }
            Some(codes)
        };
        let native_text = if codepoints.is_some() { "" } else { &text };
        let config = GenerationConfig {
            speed,
            silence_scale: 1.0,
            phoneme_codepoints: codepoints,
            ..Default::default()
        };
        let state = Rc::new(RefCell::new((audio, false, None)));
        let callback = Rc::clone(&state);
        let result = self.tts.generate_with_config(
            native_text,
            &config,
            Some(move |samples: &[f32], _: f32| {
                let mut state = callback.borrow_mut();
                if state.2.is_none() && !samples.is_empty() {
                    state.1 = true;
                    state.2 = (state.0)(samples).err();
                }
                state.2.is_none()
            }),
        );
        let mut state = state.borrow_mut();
        if let Some(error) = state.2.take() {
            return Err(error);
        }
        if state.1 {
            return Ok(true);
        }
        if let Some(result) = result.filter(|result| !result.samples().is_empty()) {
            // The Kitten implementation returns PCM directly and does not emit a callback.
            (state.0)(result.samples())?;
            return Ok(true);
        }
        Ok(false)
    }
}

// The worker serializes all phonemization requests. The eSpeak data is installed
// next to the executable, so synthesis requires no shared writable temp directory.
fn phonemes(text: &str, voice: &str) -> Option<Vec<Vec<i32>>> {
    static INITIALIZED: OnceLock<bool> = OnceLock::new();
    if !*INITIALIZED.get_or_init(|| {
        let directory = std::env::current_exe().ok().and_then(|exe| {
            let data = exe.parent()?.join("espeak-ng-data");
            CString::new(data.as_os_str().as_bytes()).ok()
        });
        directory.is_some_and(|path| {
            // SAFETY: the path is a NUL-terminated string held through initialization.
            (unsafe { phonemizer::PiperPhonemizeInitialize(path.as_ptr()) }) > 0
        })
    }) {
        return None;
    }
    let text = CString::new(text).ok()?;
    let voice = CString::new(voice).ok()?;
    // SAFETY: both strings remain live for the synchronous request.
    let handle = unsafe { phonemizer::PiperPhonemizeText(text.as_ptr(), voice.as_ptr()) };
    let result = Phonemes(NonNull::new(handle.cast_mut())?);
    // SAFETY: all subsequent phoneme queries borrow the live result.
    let sentences = unsafe { phonemizer::PiperPhonemizeResultGetNumSentences(handle) };
    let sentences = (0..sentences)
        .filter_map(|index| {
            // SAFETY: the index is within the result's reported sentence count.
            let count = unsafe { phonemizer::PiperPhonemizeResultGetNumPhonemes(handle, index) };
            if count <= 0 {
                return None;
            }
            // SAFETY: the pointer gives the complete borrowed sentence when nonnull.
            let phonemes = unsafe { phonemizer::PiperPhonemizeResultGetPhonemes(handle, index) };
            (!phonemes.is_null())
                .then(|| unsafe { std::slice::from_raw_parts(phonemes, count as usize).to_vec() })
        })
        .collect();
    drop(result);
    Some(sentences)
}

struct Phonemes(NonNull<phonemizer::PiperPhonemizeResult>);

impl Drop for Phonemes {
    fn drop(&mut self) {
        // SAFETY: this owner frees the one result transferred on success.
        unsafe { phonemizer::PiperPhonemizeDestroyResult(self.0.as_ptr()) };
    }
}

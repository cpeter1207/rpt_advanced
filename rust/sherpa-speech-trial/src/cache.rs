//! Complete rendered sentence audio for one trial worker.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

const IDLE_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_SAMPLES: usize = 16 * 1024 * 1024 / size_of::<f32>();
const MAX_ENTRIES: usize = 4096;

/// Synthesis identity includes the model, speed, and fully rendered sentence.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SentenceKey {
    /// The selected voice model.
    pub model: PathBuf,
    /// Playback speed applied during synthesis.
    pub speed_percent: u32,
    /// The exact text, including any resolved values.
    pub text: String,
}

/// Complete source-rate audio, shareable after its cache entry expires.
#[derive(Clone)]
pub struct Clip {
    /// Original sample rate in Hz.
    pub rate: u32,
    /// Complete mono PCM, before applying the requested playback gain.
    pub samples: Arc<[f32]>,
}

struct Entry {
    clip: Clip,
    last_used: Instant,
}

/// Holds up to 16 MiB of complete PCM, plus keys. Active users can retain a clip after eviction.
#[derive(Default)]
pub struct Cache {
    entries: HashMap<SentenceKey, Entry>,
    samples: usize,
}

impl Cache {
    /// Borrow a complete clip for playback and refresh its idle timeout.
    pub fn get(&mut self, key: &SentenceKey, now: Instant) -> Option<Clip> {
        self.lookup(key, now, true)
    }

    /// Check for a complete clip without counting a warmup lookup as playback.
    pub fn peek(&mut self, key: &SentenceKey, now: Instant) -> Option<Clip> {
        self.lookup(key, now, false)
    }

    fn lookup(&mut self, key: &SentenceKey, now: Instant, playback: bool) -> Option<Clip> {
        let entry = self.entries.get_mut(key)?;
        if now.saturating_duration_since(entry.last_used) >= IDLE_LIMIT {
            self.remove(key);
            return None;
        }
        if playback {
            entry.last_used = now;
        }
        Some(entry.clip.clone())
    }

    /// Store audio only after synthesis completed successfully. Discard partial or cancelled results.
    pub fn insert(&mut self, key: SentenceKey, clip: Clip, now: Instant) -> bool {
        let count = clip.samples.len();
        if clip.rate == 0
            || count == 0
            || count > MAX_SAMPLES
            || clip.samples.iter().any(|sample| !sample.is_finite())
        {
            return false;
        }
        self.expire(now);
        self.remove(&key);
        while self.samples + count > MAX_SAMPLES || self.entries.len() >= MAX_ENTRIES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
                .expect("a full cache has an entry");
            self.remove(&oldest);
        }
        self.samples += count;
        self.entries.insert(
            key,
            Entry {
                clip,
                last_used: now,
            },
        );
        true
    }

    /// Remove entries that have remained idle for at least 24 hours.
    pub fn expire(&mut self, now: Instant) {
        self.entries.retain(|_, entry| {
            if now.saturating_duration_since(entry.last_used) < IDLE_LIMIT {
                return true;
            }
            self.samples -= entry.clip.samples.len();
            false
        });
    }

    fn remove(&mut self, key: &SentenceKey) {
        if let Some(entry) = self.entries.remove(key) {
            self.samples -= entry.clip.samples.len();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn key(text: &str) -> SentenceKey {
        SentenceKey {
            model: "/voice/amy.sherpa.onnx".into(),
            speed_percent: 90,
            text: text.to_owned(),
        }
    }

    fn clip(samples: Arc<[f32]>) -> Clip {
        Clip {
            rate: 16_000,
            samples,
        }
    }

    #[test]
    fn selected_voice_speed_and_rendered_values_identify_distinct_sentences() {
        let mut cache = Cache::default();
        let now = Instant::now();
        let rendered = key("Voltage is 13.25 volts.");
        assert!(cache.insert(rendered.clone(), clip(Arc::from([0.1, 0.5])), now));
        let audio = cache.get(&rendered, now).unwrap();
        assert_eq!(audio.rate, 16_000);
        assert_eq!(&*audio.samples, &[0.1, 0.5]);
        assert!(cache.get(&key("Voltage is 13.35 volts."), now).is_none());
        assert!(
            cache
                .get(
                    &SentenceKey {
                        speed_percent: 100,
                        ..rendered.clone()
                    },
                    now
                )
                .is_none()
        );
        assert!(
            cache
                .get(
                    &SentenceKey {
                        model: "/voice/other.sherpa.onnx".into(),
                        ..rendered
                    },
                    now
                )
                .is_none()
        );
    }

    #[test]
    fn playback_refreshes_idle_expiry_but_unaccessed_audio_retires_after_24_hours() {
        let mut cache = Cache::default();
        let now = Instant::now();
        let hours = |count: u64| Duration::from_secs(count * 3_600);
        let played = key("Weather is clear.");
        let idle = key("No links.");
        assert!(cache.insert(played.clone(), clip(Arc::from([0.1])), now));
        assert!(cache.insert(idle.clone(), clip(Arc::from([0.2])), now));
        assert!(cache.get(&played, now + hours(23)).is_some());
        cache.expire(now + hours(24));
        assert!(cache.get(&idle, now + hours(24)).is_none());
        assert!(cache.get(&played, now + hours(24)).is_some());
        assert!(cache.get(&played, now + hours(48)).is_none());
    }

    #[test]
    fn peek_returns_the_source_rate_without_extending_expiry() {
        let mut cache = Cache::default();
        let now = Instant::now();
        let sentence = key("0247 weather report.");
        let audio = Clip {
            rate: 22_050,
            samples: Arc::from([0.5, -0.5]),
        };
        assert!(cache.insert(sentence.clone(), audio.clone(), now));
        let warm = cache
            .peek(&sentence, now + IDLE_LIMIT - Duration::from_secs(1))
            .unwrap();
        assert_eq!(warm.rate, audio.rate);
        assert!(Arc::ptr_eq(&warm.samples, &audio.samples));
        assert!(cache.peek(&sentence, now + IDLE_LIMIT).is_none());
        assert!(cache.get(&sentence, now + IDLE_LIMIT).is_none());
    }

    #[test]
    fn bounded_pcm_uses_least_recent_playback_when_space_is_needed() {
        let mut cache = Cache::default();
        let first = key("first");
        let second = key("second");
        let last = key("last");
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        let large: Arc<[f32]> = vec![0.25; MAX_SAMPLES / 2].into();
        assert!(cache.insert(first.clone(), clip(Arc::clone(&large)), now));
        assert!(cache.insert(second.clone(), clip(large), later));
        let latest = later + Duration::from_secs(1);
        assert!(cache.get(&first, latest).is_some());
        assert!(cache.insert(last.clone(), clip(Arc::from([0.1])), latest));
        assert!(cache.get(&first, latest).is_some());
        assert!(cache.get(&second, latest).is_none());
        assert!(cache.get(&last, latest).is_some());
    }

    #[test]
    fn refuses_empty_nonfinite_and_rate_less_pcm() {
        let mut cache = Cache::default();
        let now = Instant::now();
        assert!(!cache.insert(key("Silence"), clip(Arc::from([])), now));
        assert!(!cache.insert(key("Corrupt"), clip(Arc::from([f32::NAN])), now));
        let no_rate = Clip {
            rate: 0,
            samples: Arc::from([0.1]),
        };
        assert!(!cache.insert(key("No rate"), no_rate, now));
    }
}

//! Controller-owned speech fragment planning and source-rate PCM cache.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicI64, Ordering},
    },
};

use super::speech_disk::DiskCache;

#[path = "speech_quantities.rs"]
mod quantities;
#[path = "../../../media-support/src/sentences.rs"]
mod sentences;

/// Rendered Fluent variable boundaries. Embedded separators are removed before synthesis.
const QUANTITY_START: char = '\u{2062}';
const VARIABLE_START: char = '\u{2066}';
const VARIABLE_END: char = '\u{2069}';
const TIMED_START: char = '\u{2067}';
const SECOND_START: char = '\u{2068}';
const TIME_PART: char = '\u{2063}';
const SENTENCE_PAUSE_MS: u16 = 200;
const MAX_SAMPLES: usize = 16 * 1024 * 1024 / size_of::<f32>();

pub(super) struct Fragment {
    pub(super) text: String,
    pub(super) pause_ms: u16,
    pub(super) period: Option<i64>,
}

fn append(parts: &mut Vec<Fragment>, text: &str, pause_ms: &mut u16) {
    let text = text.trim_matches(|ch: char| ch.is_whitespace() || [',', ';'].contains(&ch));
    if text.chars().any(char::is_alphanumeric) {
        parts.push(Fragment {
            text: text.to_owned(),
            pause_ms: if parts.is_empty() { 0 } else { *pause_ms },
            period: None,
        });
        *pause_ms = 0;
    }
}

fn literal(parts: &mut Vec<Fragment>, text: &str, pause_ms: &mut u16) {
    for sentence in sentences::split(text) {
        let first = parts.len();
        let without_quotes = sentence.trim_end_matches(['"', '\'', '”', '’', ')', ']', '»']);
        let body = without_quotes.trim_end_matches(['.', '!', '?', '…', '。', '！', '？']);
        let sentence_end = body.len() != without_quotes.len();
        let whitespace_spelling = body.split_whitespace().count() > 1
            && body.split_whitespace().all(|glyph| {
                glyph == "zero"
                    || glyph.as_bytes().first().is_some_and(|byte| {
                        glyph.len() == 1 && (byte.is_ascii_digit() || byte.is_ascii_uppercase())
                    })
            });
        if whitespace_spelling {
            for glyph in body.split_whitespace() {
                append(parts, if glyph == "zero" { "0" } else { glyph }, pause_ms);
                *pause_ms = 100;
            }
            *pause_ms = 50;
        } else {
            let mut start = 0;
            for word in sentence.split_whitespace() {
                let token = word.trim_matches(|ch: char| ".,!?;:".contains(ch));
                let body = token.strip_prefix("node,").unwrap_or(token);
                let spelled = body.contains(',')
                    && body.split(',').all(|glyph| {
                        let [byte] = glyph.as_bytes() else {
                            return false;
                        };
                        byte.is_ascii_alphanumeric() || *byte == b'/'
                    });
                let callsign = body.bytes().any(|byte| byte.is_ascii_uppercase())
                    && body.bytes().any(|byte| byte.is_ascii_digit())
                    && body.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'/'
                    });
                if !spelled && !callsign {
                    continue;
                }
                let index = word.as_ptr() as usize - sentence.as_ptr() as usize;
                append(parts, &sentence[start..index], pause_ms);
                if token.starts_with("node,") {
                    append(parts, "node", pause_ms);
                    *pause_ms = 50;
                } else if !parts.is_empty() && *pause_ms == 0 {
                    *pause_ms = 50;
                }
                let digits = body.split(',').flat_map(|part| part.as_bytes());
                for byte in digits {
                    let fragment = std::str::from_utf8(std::slice::from_ref(byte))
                        .expect("checked ASCII identity");
                    append(
                        parts,
                        if fragment == "/" { "slash" } else { fragment },
                        pause_ms,
                    );
                    *pause_ms = 100;
                }
                *pause_ms = 50;
                start = index + word.len();
            }
            append(parts, &sentence[start..], pause_ms);
        }
        if sentence_end && parts.len() > first {
            *pause_ms = SENTENCE_PAUSE_MS;
        }
    }
}

fn timed_component(parts: &mut Vec<Fragment>, text: &str, pause: &mut u16) {
    fn units(parts: &mut Vec<Fragment>, text: &str, pause: &mut u16) {
        for word in text.split([',', ';']) {
            if !word.trim().is_empty() {
                literal(parts, word, pause);
                *pause = 50;
            }
        }
    }
    let mut prefix = 0;
    for word in text.split_whitespace() {
        let number = word.trim_end_matches([',', '.', ';']);
        if !number.parse::<u8>().is_ok_and(|value| value < 60) {
            continue;
        }
        let index = word.as_ptr() as usize - text.as_ptr() as usize;
        units(parts, &text[prefix..index], pause);
        append(parts, number, pause);
        *pause = 50;
        prefix = index + word.len();
    }
    units(parts, &text[prefix..], pause);
}

pub(super) fn fragments(mut text: &str) -> Vec<Fragment> {
    let mut parts = Vec::new();
    let mut pause = 0;
    while let Some((index, marker)) = text.char_indices().find(|(_, marker)| {
        matches!(
            *marker,
            VARIABLE_START | TIMED_START | SECOND_START | QUANTITY_START
        )
    }) {
        literal(&mut parts, &text[..index], &mut pause);
        let rest = &text[index + marker.len_utf8()..];
        let (variable, after) = rest.split_once(VARIABLE_END).unwrap_or((rest, ""));
        let first = parts.len();
        pause = pause.max(50);
        if marker == QUANTITY_START
            && let Some(numbers) = quantities::quantity(variable)
        {
            for number in numbers {
                append(&mut parts, &number, &mut pause);
                pause = 50;
            }
        } else {
            for component in variable.split(TIME_PART) {
                if marker == SECOND_START {
                    timed_component(&mut parts, component, &mut pause);
                } else {
                    literal(&mut parts, component, &mut pause);
                }
                pause = 100;
            }
        }
        for fragment in &mut parts[first..] {
            fragment.period = match marker {
                TIMED_START => Some(60),
                SECOND_START => Some(1),
                _ => None,
            };
        }
        pause = 50;
        text = after;
    }
    if text.contains(TIME_PART) {
        for component in text.split(TIME_PART) {
            literal(&mut parts, component, &mut pause);
            pause = 100;
        }
    } else {
        literal(&mut parts, text, &mut pause);
    }
    parts
}

pub(super) fn pause_samples(rate: u32, milliseconds: u16, speed: u32) -> usize {
    (u64::from(rate) * u64::from(milliseconds) / (10 * u64::from(speed.max(1)))) as usize
}

pub(super) type Validity = (i64, i64);

#[cfg(test)]
fn valid_at(validity: Option<Validity>, now: i64) -> bool {
    validity.is_none_or(|(from, until)| from <= now && now < until)
}

pub(super) fn trim(mut samples: Vec<f32>) -> Vec<f32> {
    const AUDIBLE: f32 = 0.003_162;
    let Some(first) = samples.iter().position(|sample| sample.abs() >= AUDIBLE) else {
        return samples;
    };
    let last = samples
        .iter()
        .rposition(|sample| sample.abs() >= AUDIBLE)
        .unwrap();
    samples.truncate(last + 1);
    samples.drain(..first);
    samples
}

#[derive(Clone)]
pub(super) struct Clip {
    pub(super) rate: u32,
    pub(super) samples: Arc<[f32]>,
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(super) struct Key([u8; 32], Option<Validity>);

impl Key {
    pub(super) fn new(voice: [u8; 32], speed: u32, text: &str, validity: Option<Validity>) -> Self {
        Self(DiskCache::key(voice, speed, text), validity)
    }
}

type Entry = (Clip, u64);

#[derive(Default)]
struct Entries {
    pcm: HashMap<Key, Entry>,
    samples: usize,
    use_order: u64,
}

#[derive(Default)]
pub(super) struct SpeechCache {
    entries: Mutex<Entries>,
    disk: OnceLock<DiskCache>,
    now: AtomicI64,
}

impl SpeechCache {
    pub(super) fn use_disk(&self, root: PathBuf) {
        let _ = self.disk.set(DiskCache::new(root));
    }

    pub(super) fn lookup(&self, key: Key, now: i64) -> Option<Clip> {
        if key
            .1
            .is_some_and(|(from, until)| now >= from && now >= until)
        {
            return None;
        }
        let static_key = Key(key.0, None);
        {
            let mut entries = self.entries.lock().unwrap();
            entries.use_order = entries.use_order.saturating_add(1);
            let order = entries.use_order;
            let selected = if key.1.is_some() && !entries.pcm.contains_key(&key) {
                static_key
            } else {
                key
            };
            if let Some((clip, last_access)) = entries.pcm.get_mut(&selected) {
                *last_access = order;
                return Some(clip.clone());
            }
        }

        // Every persisted entry is stable. A timed lookup can also reuse that PCM.
        let clip = self.disk.get()?.get(key.0)?;
        self.insert(static_key, clip.clone());
        Some(clip)
    }

    pub(super) fn persist(&self, key: Key, model: &Path, voice: [u8; 32], clip: &Clip) {
        if key.1.is_none()
            && let Some(disk) = self.disk.get()
            && DiskCache::voice_key(model) == voice
        {
            disk.store(key.0, clip);
        }
    }

    pub(super) fn insert(&self, key: Key, clip: Clip) {
        if clip.samples.len() > MAX_SAMPLES || key.1.is_some_and(|(_, until)| self.now() >= until) {
            return;
        }
        let mut entries = self.entries.lock().unwrap();
        if let Some((prior, _)) = entries.pcm.remove(&key) {
            entries.samples -= prior.samples.len();
        }
        while entries.samples + clip.samples.len() > MAX_SAMPLES {
            // The new clip fits by itself, so the excess comes from resident clips.
            let oldest = *entries
                .pcm
                .iter()
                .min_by_key(|(_, (_, order))| *order)
                .expect("positive cached samples require a resident clip")
                .0;
            let (previous, _) = entries
                .pcm
                .remove(&oldest)
                .expect("the selected clip stays present under the cache lock");
            entries.samples -= previous.samples.len();
        }
        entries.use_order = entries.use_order.saturating_add(1);
        let order = entries.use_order;
        entries.samples += clip.samples.len();
        entries.pcm.insert(key, (clip, order));
    }

    pub(super) fn now(&self) -> i64 {
        self.now.load(Ordering::Acquire)
    }

    pub(super) fn expire(&self, now: i64) {
        if self.now.swap(now, Ordering::AcqRel) == now {
            return;
        }
        let mut entries = self.entries.lock().unwrap();
        let mut removed = 0;
        entries.pcm.retain(|key, (clip, _)| {
            let valid = key.1.is_none_or(|(_, until)| now < until);
            if !valid {
                removed += clip.samples.len();
            }
            valid
        });
        entries.samples -= removed;
    }
}

#[cfg(test)]
#[path = "speech_tests.rs"]
mod tests;

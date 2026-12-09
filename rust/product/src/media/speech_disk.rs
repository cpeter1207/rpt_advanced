//! Bounded, disposable mono Opus recordings shared across controller starts.

use super::speech::Clip;
use crate::voice_storage::{decode_cache, encode_cache, read_at_file_size};
use rpt_advanced_core::config::resources::profiles::public_messages::telemetry::DEFAULT_SPEECH_VOICE;
use rptadv_peer_support::working_files::immutable::artifact_sha256;
use std::{
    env, fs,
    fs::{DirBuilder, File, OpenOptions},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::SystemTime,
};

const MAGIC: &[u8; 8] = b"RPTOGG02";
pub(super) const MAX_RECORD_BYTES: usize = 1024 * 1024;
// Bound decoded memory even when a forged cache file contains very small packets.
const MAX_SOURCE_SAMPLES: usize = 256 * 1024;
const MAX_DECODED_SAMPLES: usize = MAX_SOURCE_SAMPLES * 6;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 2048;
const WORKER: &str = match option_env!("RPTADV_SHERPA_WORKER_PATH") {
    Some(path) => path,
    None if cfg!(target_arch = "aarch64") => {
        "/usr/lib/aarch64-linux-gnu/rpt_advanced/sherpa/sherpa-speech"
    }
    None if cfg!(target_arch = "x86_64") => {
        "/usr/lib/x86_64-linux-gnu/rpt_advanced/sherpa/sherpa-speech"
    }
    None => "/usr/libexec/rpt-advanced/sherpa-speech",
};

/// Best-effort storage in a directory reserved for regenerable speech audio.
pub(super) struct DiskCache {
    root: PathBuf,
}

impl DiskCache {
    /// Select the directory without touching the filesystem.
    pub(super) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Capture the local model and inputs which can change its generated PCM.
    pub(super) fn voice_key(model: &Path) -> [u8; 32] {
        // Match the Sherpa provider's search rules for configured bare model names.
        let installed = (model.components().count() == 1 && !model.is_file())
            .then(|| {
                [
                    "/opt/rpt-advanced-tts/voices",
                    "/usr/lib/piper-tts/voices",
                    "/usr/share/piper-voices",
                ]
                .into_iter()
                .map(|root| Path::new(root).join(model))
                .find(|candidate| candidate.is_file())
            })
            .flatten();
        let model = installed.as_deref().unwrap_or(model);
        let mut identity = Vec::from(MAGIC.as_slice());
        stamp_model(&mut identity, model);
        // An incompatible or missing legacy model can return packaged Amy Low.
        // Include its identity even when the configured file exists.
        let fallback = Path::new(DEFAULT_SPEECH_VOICE);
        if model != fallback {
            stamp_model(&mut identity, fallback);
        }
        let worker = env::var_os("RPTADV_SHERPA_WORKER")
            .map_or_else(|| PathBuf::from(WORKER), PathBuf::from);
        stamp_file(&mut identity, &worker);
        if let Some(parent) = worker.parent() {
            for name in [
                "libsherpa-onnx-c-api.so",
                "libonnxruntime.so",
                "libpiper_phonemize_core.so",
            ] {
                stamp_file(&mut identity, &parent.join("sherpa-runtime").join(name));
            }
        }
        artifact_sha256(&identity)
    }

    /// Derive an opaque name from identity, synthesis speed and exact fragment text.
    pub(super) fn key(voice: [u8; 32], speed: u32, text: &str) -> [u8; 32] {
        let mut identity = Vec::with_capacity(MAGIC.len() + voice.len() + 4 + text.len());
        identity.extend_from_slice(MAGIC);
        identity.extend_from_slice(&voice);
        identity.extend_from_slice(&speed.to_le_bytes());
        identity.extend_from_slice(text.as_bytes());
        artifact_sha256(&identity)
    }

    /// Read a complete validated record. Missing, replaced or corrupt data is a cache miss.
    pub(super) fn get(&self, key: [u8; 32]) -> Option<Clip> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(&key))
            .ok()?;
        let meta = file.metadata().ok()?;
        let length = usize::try_from(meta.len()).ok()?;
        if !meta.is_file() || length == 0 || length > MAX_RECORD_BYTES {
            return None;
        }
        #[cfg(test)]
        tests::after_record_size_checked();
        let record = read_at_file_size(&mut file, meta.len()).ok()?;
        let decoded = decode_cache(&record, MAX_DECODED_SAMPLES, &key).ok()?;
        Some(Clip {
            rate: decoded.rate,
            samples: decoded.samples.into(),
        })
    }

    /// Publish newly synthesized static audio only from the idle cache owner.
    pub(super) fn store(&self, key: [u8; 32], clip: &Clip) {
        if clip.samples.len() <= MAX_SOURCE_SAMPLES {
            let _ = self.publish(key, clip);
        }
    }

    fn path(&self, key: &[u8; 32]) -> PathBuf {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut name = String::with_capacity(69);
        for &byte in key {
            name.push(char::from(HEX[usize::from(byte >> 4)]));
            name.push(char::from(HEX[usize::from(byte & 15)]));
        }
        name.push_str(".opus");
        self.root.join(name)
    }

    fn publish(&self, key: [u8; 32], clip: &Clip) -> io::Result<()> {
        if self.get(key).is_some() {
            return Ok(());
        }
        self.publish_after_miss(key, clip)
    }

    fn publish_after_miss(&self, key: [u8; 32], clip: &Clip) -> io::Result<()> {
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&self.root)?;
        if !fs::symlink_metadata(&self.root)?.is_dir() {
            return Ok(());
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join(".write-lock"))?;
        // SAFETY: the live descriptor owns the advisory lock until it closes.
        if !lock.metadata()?.is_file()
            || unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
            || self.get(key).is_some()
        {
            return Ok(());
        }
        let Ok(record) = encode_cache(clip.rate, &clip.samples, &key) else {
            return Ok(());
        };
        // The capped encoder bounds new records. Reads still enforce the independent disk limit.
        let target = self.path(&key);
        let pending = self.root.join(".pending");
        remove_if_present(&pending)?;
        // Valid records are immutable. Only the idle writer replaces rejected records.
        remove_if_present(&target)?;
        self.reserve(record.len())?;

        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&pending)?;
            file.write_all(&record)?;
            file.sync_all()?;
            // Link publishes a complete record without overwriting a competing destination.
            fs::hard_link(&pending, &target)
        })();
        let removed = remove_if_present(&pending);
        result.and(removed)?;
        File::open(&self.root)?.sync_all()
    }

    fn reserve(&self, incoming: usize) -> io::Result<()> {
        let mut entries = Vec::new();
        let mut total = incoming as u64;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let encoded = name.as_encoded_bytes();
            let stem = encoded
                .strip_suffix(b".opus")
                .or_else(|| encoded.strip_suffix(b".pcm"));
            if !stem.is_some_and(|stem| stem.len() == 64 && stem.iter().all(u8::is_ascii_hexdigit))
                || !entry.file_type()?.is_file()
            {
                continue;
            }
            let metadata = entry.metadata()?;
            total = total.saturating_add(metadata.len());
            entries.push((
                metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                entry.path(),
                metadata.len(),
            ));
        }
        if total <= MAX_BYTES as u64 && entries.len() < MAX_ENTRIES {
            return Ok(());
        }
        // Avoid touching file timestamps on every playback. Evict oldest publications.
        entries.sort_unstable();
        let mut remaining = entries.len();
        for (_, path, bytes) in entries {
            remove_if_present(&path)?;
            total = total.saturating_sub(bytes);
            remaining -= 1;
            if total <= MAX_BYTES as u64 && remaining < MAX_ENTRIES {
                break;
            }
        }
        Ok(())
    }
}

fn stamp_model(identity: &mut Vec<u8>, model: &Path) {
    stamp_file(identity, model);
    let mut json = model.as_os_str().to_os_string();
    json.push(".json");
    stamp_file(identity, Path::new(&json));
    if let Some(parent) = model.parent() {
        for sidecar in ["tokens.txt", "lexicon.txt", "voices.bin"] {
            stamp_file(identity, &parent.join(sidecar));
        }
    }
}

fn stamp_file(identity: &mut Vec<u8>, path: &Path) {
    let name = path.as_os_str().as_encoded_bytes();
    identity.extend_from_slice(&(name.len() as u64).to_le_bytes());
    identity.extend_from_slice(name);
    if let Ok(metadata) = fs::metadata(path)
        && metadata.is_file()
    {
        identity.push(1);
        for stamp in [metadata.dev(), metadata.ino(), metadata.len()] {
            identity.extend_from_slice(&stamp.to_le_bytes());
        }
        for stamp in [
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ] {
            identity.extend_from_slice(&stamp.to_le_bytes());
        }
    } else {
        identity.push(0);
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::{
        cell::Cell,
        sync::atomic::{AtomicU64, Ordering},
    };

    thread_local! {
        static AFTER_RECORD_SIZE_CHECKED: Cell<Option<Box<dyn FnOnce()>>> =
            const { Cell::new(None) };
    }

    pub(super) fn after_record_size_checked() {
        if let Some(change) = AFTER_RECORD_SIZE_CHECKED.take() {
            change();
        }
    }

    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "rpt-speech-disk-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            if self.0.is_dir() {
                fs::remove_dir_all(&self.0).unwrap();
            }
        }
    }

    fn key(model: &std::path::Path, speed: u32, text: &str) -> [u8; 32] {
        DiskCache::key(DiskCache::voice_key(model), speed, text)
    }

    fn clip(samples: &[f32]) -> crate::media::speech::Clip {
        crate::media::speech::Clip {
            rate: 16_000,
            samples: samples.into(),
        }
    }

    #[test]
    fn reopens_opus_and_preserves_the_first_valid_write() {
        let dir = Scratch::new();
        let root = dir.0.join("cache");
        let voice = dir.0.join("voice.sherpa.onnx");
        fs::write(&voice, b"model").unwrap();
        let cache = DiskCache::new(root.clone());
        cache.store(
            key(&voice, 100, "My private station identifier"),
            &clip(&[0.2, -0.5]),
        );
        drop(cache);

        let cache = DiskCache::new(root.clone());
        let saved = cache
            .get(key(&voice, 100, "My private station identifier"))
            .unwrap();
        assert_eq!(saved.rate, 16_000);
        assert_eq!(saved.samples.len(), 2);
        let record = cache.path(&key(&voice, 100, "My private station identifier"));
        let original = fs::read(&record).unwrap();
        assert!(original.starts_with(b"OggS"));
        cache.store(
            key(&voice, 100, "My private station identifier"),
            &clip(&[0.7]),
        );
        assert_eq!(fs::read(&record).unwrap(), original);
        let other = cache.path(&key(&voice, 100, "another entry"));
        fs::copy(&record, other).unwrap();
        assert!(cache.get(key(&voice, 100, "another entry")).is_none());
        let name = record.file_stem().unwrap().to_str().unwrap();
        assert_eq!(name.len(), 64);
        assert!(name.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(
            !fs::read(record)
                .unwrap()
                .windows(b"My private station identifier".len())
                .any(|part| part == b"My private station identifier")
        );
    }

    #[test]
    fn a_cache_record_that_changes_size_during_read_is_rebuilt_on_the_next_store() {
        let dir = Scratch::new();
        let cache = DiskCache::new(dir.0.join("cache"));
        let voice = dir.0.join("voice.sherpa.onnx");
        let other = key(&voice, 100, "Station identifier");
        cache.store(other, &clip(&[0.3; 64]));
        let sibling = fs::read(cache.path(&other)).unwrap();

        for (text, grew) in [("Station status", false), ("Station time", true)] {
            let entry = key(&voice, 100, text);
            cache.store(entry, &clip(&[0.25; 160]));
            assert_eq!(cache.get(entry).unwrap().samples.len(), 160);
            let target = cache.path(&entry);
            let writer = OpenOptions::new().write(true).open(&target).unwrap();
            let size = writer.metadata().unwrap().len();
            let changed = if grew { size + 1 } else { size - 1 };
            AFTER_RECORD_SIZE_CHECKED.set(Some(Box::new(move || {
                writer.set_len(changed).unwrap();
            })));
            assert!(cache.get(entry).is_none());
            assert_eq!(fs::metadata(&target).unwrap().len(), changed);
            assert_eq!(fs::read(cache.path(&other)).unwrap(), sibling);

            let repaired = clip(&[-0.3; 96]);
            cache.store(entry, &repaired);
            let decoded = cache.get(entry).unwrap();
            assert_eq!((decoded.rate, decoded.samples.len()), (16_000, 96));
            assert!(!cache.root.join(".pending").exists());
        }
    }

    #[test]
    fn a_cache_read_preserves_the_open_file_when_the_path_is_replaced() {
        let dir = Scratch::new();
        let cache = DiskCache::new(dir.0.join("cache"));
        let replacement = DiskCache::new(dir.0.join("replacement"));
        let entry = key(&dir.0.join("voice.sherpa.onnx"), 100, "Ready");
        cache.store(entry, &clip(&[0.25; 160]));
        replacement.store(entry, &clip(&[-0.3; 96]));

        let old = cache.path(&entry);
        let new = replacement.path(&entry);
        AFTER_RECORD_SIZE_CHECKED.set(Some(Box::new(move || fs::rename(new, old).unwrap())));
        let in_use = cache.get(entry).unwrap();
        assert_eq!((in_use.rate, in_use.samples.len()), (16_000, 160));
        let next = cache.get(entry).unwrap();
        assert_eq!((next.rate, next.samples.len()), (16_000, 96));
    }

    #[test]
    fn a_cache_fill_between_lookup_and_writer_lock_is_preserved() {
        let dir = Scratch::new();
        let root = dir.0.join("cache");
        let winner = DiskCache::new(root.clone());
        let waiting = DiskCache::new(root);
        let entry = key(&dir.0.join("voice.sherpa.onnx"), 100, "ready");

        // The pending writer has missed the entry but has not acquired its lock.
        assert!(waiting.get(entry).is_none());
        winner.publish(entry, &clip(&[0.2, -0.3])).unwrap();
        let record = winner.path(&entry);
        let first = fs::read(&record).unwrap();

        waiting.publish_after_miss(entry, &clip(&[0.5])).unwrap();
        assert_eq!(fs::read(record).unwrap(), first);
        assert_eq!(waiting.get(entry).unwrap().samples.len(), 2);
    }

    #[test]
    fn repairing_a_changed_speech_record_preserves_the_completed_replacement() {
        let dir = Scratch::new();
        let cache = DiskCache::new(dir.0.join("cache"));
        let publisher = DiskCache::new(dir.0.join("publisher"));
        let model = dir.0.join("voice.sherpa.onnx");

        for (text, grows) in [("Station ready", false), ("Station time", true)] {
            let entry = key(&model, 100, text);
            cache.store(entry, &clip(&[0.125; 64]));
            publisher.store(entry, &clip(&[0.25; 96]));
            let target = cache.path(&entry);
            let published = publisher.path(&entry);
            let expected = fs::read(&published).unwrap();
            let former = OpenOptions::new().write(true).open(&target).unwrap();
            let size = former.metadata().unwrap().len();
            let replacement = target.clone();

            AFTER_RECORD_SIZE_CHECKED.set(Some(Box::new(move || {
                // The reader has the old file open. Publish the complete clip
                // while the retained file no longer matches the inspected size.
                former
                    .set_len(if grows { size + 1 } else { size - 1 })
                    .unwrap();
                fs::rename(published, replacement).unwrap();
            })));
            cache.store(entry, &clip(&[-0.25; 128]));

            assert_eq!(fs::read(&target).unwrap(), expected);
            let pcm = cache.get(entry).unwrap();
            assert_eq!((pcm.rate, pcm.samples.len()), (16_000, 96));
            assert!(!cache.root.join(".pending").exists());
        }
    }

    #[test]
    fn managed_start_reuses_the_provisioned_speech_cache() {
        use crate::{fixture, lifecycle::Engine, management::ManagedStore};
        use rpt_advanced_core::{config::resources::candidate::ResourceId, media::SpeechSource};
        use rptadv_peer_support::working_files::{CaptureLimits, WorkingFiles};
        use std::sync::Arc;

        let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = Scratch::new();
        let configuration = dir.0.join("configuration");
        DirBuilder::new()
            .mode(0o700)
            .create(&configuration)
            .unwrap();
        let identity: ResourceId = "31271e86-b1d8-490a-b576-008d69fa0428".parse().unwrap();
        drop(WorkingFiles::provision(&configuration, identity.uuid()).unwrap());
        let store = Arc::new(
            ManagedStore::open(
                &configuration,
                identity,
                CaptureLimits {
                    max_paths: 100,
                    max_path_bytes: 256,
                    max_file_bytes: 10_000,
                    max_total_bytes: 100_000,
                },
            )
            .unwrap(),
        );
        let root = dir.0.join("speech-cache");
        let source = SpeechSource {
            text: "Station ready.".into(),
            model: dir.0.join("cache-only.onnx"),
            speed_percent: 100,
            level_db: 0,
        };
        let key = key(&source.model, source.speed_percent, &source.text);
        let cache = DiskCache::new(root.clone());
        let pcm: [f32; 320] =
            std::array::from_fn(|i| 0.25 * (i as f32 * std::f32::consts::TAU / 32.0).sin());
        cache.store(key, &clip(&pcm));
        let record = cache.path(&key);
        let original = fs::read(&record).unwrap();

        // SAFETY: the fixture and adapter operations tables are static.
        let engine = unsafe {
            Engine::start_management(
                store,
                fixture::host_descriptor(),
                fixture::control_descriptor(),
                rptadv_file_adapter::rptadv_file_adapter_descriptor().cast(),
                rptadv_speech_adapter::rptadv_speech_adapter_descriptor().cast(),
                Some(root),
            )
        }
        .unwrap();
        let media = engine.run(|host| Ok(host.media.clone())).unwrap();
        let warmed = media.warm_speech(&source, &|| false);
        drop(media);
        assert!(engine.stop());
        assert_eq!(warmed, Ok(()));
        assert_eq!(fs::read(record).unwrap(), original);
    }

    #[test]
    fn cached_announcement_spells_the_callsign_and_keeps_the_grouped_number_in_prose() {
        use crate::media::NativeMediaPreparer;
        use rpt_advanced_core::media::SpeechSource;

        let dir = Scratch::new();
        let root = dir.0.join("cache");
        let cache = DiskCache::new(root.clone());
        let source = SpeechSource {
            text: "Contact K1A at 1,250 metres.".into(),
            model: dir.0.join("voice.onnx"),
            speed_percent: 100,
            level_db: 0,
        };
        let mut expected = Vec::new();
        for (index, (text, pause_samples)) in [
            ("Contact", 0),
            ("K", 800),
            ("1", 1_600),
            ("A", 1_600),
            ("at 1,250 metres.", 800),
        ]
        .into_iter()
        .enumerate()
        {
            let key = key(&source.model, 100, text);
            let pcm: Vec<_> = (0..320 * (index + 1))
                .map(|i| 0.25 * (i as f32 * std::f32::consts::TAU / 32.0).sin())
                .collect();
            cache.store(key, &clip(&pcm));
            let decoded = cache.get(key).unwrap();
            expected.resize(expected.len() + pause_samples, 0.0);
            expected.extend_from_slice(&decoded.samples);
        }
        let preparer =
            NativeMediaPreparer::new(Path::new("unused"), Path::new("unused"), 30_000).unwrap();
        preparer.use_speech_cache_directory(root);
        let rendered = preparer
            .speech
            .render_speech(&source, None, 0, &|| false)
            .unwrap();
        assert_eq!(rendered.sample_rate_hz(), 16_000);
        assert_eq!(rendered.samples().len(), expected.len());
        assert!(
            rendered.samples() == expected.as_slice(),
            "expected the cached phrase and callsign clips with the configured pauses"
        );
    }

    #[test]
    fn cancelled_warm_keeps_pcm_in_memory_until_a_later_opus_publication() {
        use crate::media::{MediaError, NativeMediaPreparer, speech::Key};
        use rpt_advanced_core::media::SpeechSource;
        use std::cell::Cell;

        let dir = Scratch::new();
        let root = dir.0.join("cache");
        let reader = DiskCache::new(root.clone());
        let preparer =
            NativeMediaPreparer::new(Path::new("unused"), Path::new("unused"), 30_000).unwrap();
        preparer.use_speech_cache_directory(root.clone());
        let source = SpeechSource {
            text: "Station ready.".into(),
            model: dir.0.join("voice.sherpa.onnx"),
            speed_percent: 100,
            level_db: 0,
        };
        let voice = DiskCache::voice_key(&source.model);
        let entry = Key::new(voice, 100, &source.text, None);
        let source_pcm: [f32; 320] =
            std::array::from_fn(|i| 0.25 * (i as f32 * std::f32::consts::TAU / 32.0).sin());
        preparer.speech.pcm.insert(entry, clip(&source_pcm));

        assert_eq!(
            preparer.warm_speech(&source, &|| true),
            Err(MediaError::Cancelled)
        );
        let already_selected = Cell::new(false);
        // Let the idle owner select the cached PCM, then retire its disk write.
        assert_eq!(
            preparer.warm_speech(&source, &|| already_selected.replace(true)),
            Ok(())
        );
        assert!(!root.exists());
        let retained = preparer.speech.pcm.lookup(entry, 0).unwrap();
        assert_eq!(retained.samples.as_ref(), &source_pcm);

        preparer.warm_speech(&source, &|| false).unwrap();
        let reopened = reader.get(key(&source.model, 100, &source.text)).unwrap();
        assert_eq!(reopened.rate, 16_000);
        assert_eq!(reopened.samples.len(), source_pcm.len());
        assert!(reopened.samples.iter().any(|sample| sample.abs() > 0.05));
    }

    #[test]
    fn speech_cache_reopens_when_model_and_worker_paths_are_empty() {
        const CHILD: &str = "RPTADV_TEST_SPEECH_CACHE_EMPTY_PATHS";
        const CASE: &str =
            "media::speech_disk::tests::speech_cache_reopens_when_model_and_worker_paths_are_empty";
        let dir = Scratch::new();
        if env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(env::current_exe().unwrap())
                .args(["--exact", CASE, "--test-threads=1"])
                .env(CHILD, "1")
                .env("RPTADV_SHERPA_WORKER", "")
                .current_dir(&dir.0)
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        assert!(env::var_os("RPTADV_SHERPA_WORKER").unwrap().is_empty());
        let model = Path::new("");
        let cache = DiskCache::new(dir.0.join("cache"));
        let entry = key(model, 100, "Station ready.");
        cache.publish(entry, &clip(&[0.2, -0.3])).unwrap();

        let reopened = DiskCache::new(cache.root.clone());
        let saved = reopened.get(key(model, 100, "Station ready.")).unwrap();
        assert_eq!(saved.rate, 16_000);
        assert_eq!(saved.samples.len(), 2);
        assert!(
            reopened
                .get(key(Path::new("voice.onnx"), 100, "Station ready."))
                .is_none()
        );
    }

    #[test]
    fn separates_model_speed_text_and_voice_artifact_changes() {
        let dir = Scratch::new();
        let cache = DiskCache::new(dir.0.join("cache"));
        let voice = dir.0.join("voice.sherpa.onnx");
        let other = dir.0.join("other.sherpa.onnx");
        fs::write(&voice, b"first model").unwrap();
        fs::write(&other, b"first model").unwrap();
        cache.store(key(&voice, 100, "hello"), &clip(&[0.3]));
        for (model, speed, text) in [
            (&other, 100, "hello"),
            (&voice, 85, "hello"),
            (&voice, 100, "goodbye"),
        ] {
            assert!(cache.get(key(model, speed, text)).is_none());
        }

        let tokens = dir.0.join("tokens.txt");
        fs::create_dir(&tokens).unwrap();
        assert!(cache.get(key(&voice, 100, "hello")).is_some());
        fs::remove_dir(&tokens).unwrap();
        fs::write(&tokens, b"new tokens").unwrap();
        assert!(cache.get(key(&voice, 100, "hello")).is_none());
        cache.store(key(&voice, 100, "hello"), &clip(&[0.4]));
        fs::write(&voice, b"replacement model with a different length").unwrap();
        assert!(cache.get(key(&voice, 100, "hello")).is_none());

        let missing = dir.0.join("fallback.onnx");
        cache.store(key(&missing, 100, "hello"), &clip(&[0.5]));
        assert!(cache.get(key(&missing, 100, "hello")).is_some());
        fs::write(&missing, b"newly installed legacy voice").unwrap();
        assert!(cache.get(key(&missing, 100, "hello")).is_none());
    }

    #[test]
    fn treats_bad_records_as_misses_and_repairs_them_when_idle() {
        let dir = Scratch::new();
        let cache = DiskCache::new(dir.0.join("cache"));
        let voice = dir.0.join("voice.sherpa.onnx");
        cache.store(key(&voice, 100, "valid"), &clip(&[0.1, 0.6]));
        cache.store(key(&voice, 100, "nan"), &clip(&[f32::NAN]));
        cache.store(key(&voice, 100, "too loud"), &clip(&[1.1]));
        cache.store(key(&voice, 100, "empty"), &clip(&[]));
        cache.store(
            key(&voice, 100, "bad rate"),
            &crate::media::speech::Clip {
                rate: 0,
                ..clip(&[0.1])
            },
        );
        for text in ["nan", "too loud", "empty", "bad rate"] {
            assert!(cache.get(key(&voice, 100, text)).is_none());
        }

        let record = cache.path(&key(&voice, 100, "valid"));
        let mut bytes = fs::read(&record).unwrap();
        bytes.pop();
        fs::write(&record, &bytes).unwrap();
        assert!(cache.get(key(&voice, 100, "valid")).is_none());
        cache.store(key(&voice, 100, "valid"), &clip(&[0.8]));
        assert_eq!(
            cache.get(key(&voice, 100, "valid")).unwrap().samples.len(),
            1
        );

        let mut bytes = fs::read(&record).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&record, bytes).unwrap();
        assert!(cache.get(key(&voice, 100, "valid")).is_none());
    }

    #[test]
    fn cache_ignores_empty_and_oversized_records_and_only_replaces_them_with_bounded_pcm() {
        let dir = Scratch::new();
        let cache = DiskCache::new(dir.0.join("cache"));
        let voice = dir.0.join("voice.sherpa.onnx");
        let entry = key(&voice, 100, "station announcement");
        let long = crate::media::speech::Clip {
            rate: 16_000,
            samples: vec![0.2; MAX_SOURCE_SAMPLES + 1].into(),
        };
        cache.store(entry, &long);
        assert!(!cache.root.exists());

        fs::create_dir(&cache.root).unwrap();
        let target = cache.path(&entry);
        let file = File::create(&target).unwrap();
        assert!(cache.get(entry).is_none());
        file.set_len((MAX_RECORD_BYTES + 1) as u64).unwrap();
        drop(file);
        assert!(cache.get(entry).is_none());

        cache.store(entry, &clip(&[0.15, f32::NAN]));
        assert_eq!(
            fs::metadata(&target).unwrap().len(),
            (MAX_RECORD_BYTES + 1) as u64
        );
        assert!(cache.get(entry).is_none());
        assert!(!cache.root.join(".pending").exists());

        cache.store(entry, &clip(&[0.15, -0.1, 0.25]));
        assert_eq!(cache.get(entry).unwrap().samples.len(), 3);
        assert!(!cache.root.join(".pending").exists());
    }

    #[test]
    fn skips_a_busy_cache_writer_and_publishes_on_the_next_idle_pass() {
        let dir = Scratch::new();
        let root = dir.0.join("cache");
        fs::create_dir(&root).unwrap();
        let cache = DiskCache::new(root.clone());
        let voice = dir.0.join("voice.sherpa.onnx");
        let cache_key = key(&voice, 100, "Ready");
        let held = File::create(root.join(".write-lock")).unwrap();
        // SAFETY: the test holds this local descriptor through the attempted write.
        assert_eq!(
            unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        cache.store(cache_key, &clip(&[0.2, 0.3]));
        assert!(!root.join(".pending").exists());
        assert!(cache.get(cache_key).is_none());
        drop(held);

        let pending = root.join(".pending");
        fs::create_dir(&pending).unwrap();
        let note = pending.join("note");
        fs::write(&note, b"keep").unwrap();
        cache.store(cache_key, &clip(&[0.2, 0.3]));
        assert!(cache.get(cache_key).is_none());
        assert_eq!(fs::read(&note).unwrap(), b"keep");
        fs::remove_file(note).unwrap();
        fs::remove_dir(pending).unwrap();

        cache.store(cache_key, &clip(&[0.2, 0.3]));
        assert_eq!(cache.get(cache_key).unwrap().samples.len(), 2);
        assert!(!root.join(".pending").exists());
    }

    #[test]
    fn unusable_cache_location_leaves_speech_available_for_a_later_store() {
        let dir = Scratch::new();
        let root = dir.0.join("cache");
        let alias = dir.0.join("alias");
        let entry = key(&dir.0.join("voice.sherpa.onnx"), 100, "Station status");
        let speech = clip(&[0.1, -0.2, 0.15]);

        fs::create_dir(&root).unwrap();
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        DiskCache::new(alias).store(entry, &speech);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);

        let cache = DiskCache::new(root.clone());
        let lock = root.join(".write-lock");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&lock)
                .status()
                .unwrap()
                .success()
        );
        cache.store(entry, &speech);
        assert!(!cache.path(&entry).exists());
        assert!(!root.join(".pending").exists());
        fs::remove_file(lock).unwrap();

        cache.store(entry, &speech);
        assert_eq!(
            cache.get(entry).unwrap().samples.len(),
            speech.samples.len()
        );
    }

    #[test]
    fn ignores_non_record_files_and_evicts_until_the_cache_fits() {
        let dir = Scratch::new();
        let root = dir.0.join("cache");
        fs::create_dir(&root).unwrap();
        let cache = DiskCache::new(root.clone());
        let voice = dir.0.join("voice.sherpa.onnx");
        let records = [
            cache
                .path(&key(&voice, 100, "oldest"))
                .with_extension("pcm"),
            cache.path(&key(&voice, 100, "older")),
            cache.path(&key(&voice, 100, "newest")),
        ];
        for (offset, record) in records.iter().enumerate() {
            let file = File::create(record).unwrap();
            file.set_len((MAX_BYTES / 2 + 1) as u64).unwrap();
            let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(offset as u64 + 1);
            file.set_times(fs::FileTimes::new().set_modified(time))
                .unwrap();
        }
        let stray = root.join("operator-note.opus");
        fs::write(&stray, b"preserve").unwrap();
        let non_record = cache.path(&key(&voice, 100, "directory"));
        fs::create_dir(&non_record).unwrap();
        assert!(cache.get(key(&voice, 100, "directory")).is_none());
        assert!(cache.get(key(&voice, 100, "newest")).is_none());

        let published = key(&voice, 100, "new recording");
        cache.store(published, &clip(&[0.3]));
        assert!(!records[0].exists());
        assert!(!records[1].exists());
        assert!(records[2].is_file());
        assert_eq!(fs::read(&stray).unwrap(), b"preserve");
        assert!(non_record.is_dir());
        assert!(cache.get(published).is_some());
    }

    #[test]
    fn evicts_old_records_to_keep_the_entry_budget() {
        let dir = Scratch::new();
        let cache = DiskCache::new(dir.0.join("cache"));
        fs::create_dir(&cache.root).unwrap();
        let entry_path = |index| cache.root.join(format!("{index:064x}.opus"));
        for index in 0..=MAX_ENTRIES {
            let entry = File::create(entry_path(index)).unwrap();
            entry.set_len(1).unwrap();
            if index < 2 {
                let modified =
                    SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(index as u64);
                entry
                    .set_times(fs::FileTimes::new().set_modified(modified))
                    .unwrap();
            }
        }

        let incoming = key(&dir.0.join("voice.sherpa.onnx"), 100, "new recording");
        cache.store(incoming, &clip(&[0.3]));
        assert!(!entry_path(0).exists());
        assert!(!entry_path(1).exists());
        assert!(entry_path(2).is_file());
        assert!(cache.get(incoming).is_some());
        assert_eq!(
            fs::read_dir(&cache.root)
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "opus"))
                .count(),
            MAX_ENTRIES
        );
    }

    #[test]
    fn evicts_old_records_to_keep_the_total_file_budget() {
        let dir = Scratch::new();
        let root = dir.0.join("cache");
        let cache = DiskCache::new(root.clone());
        let voice = dir.0.join("voice.sherpa.onnx");
        fs::create_dir(&root).unwrap();
        let older = cache.path(&key(&voice, 100, "full"));
        fs::File::create(&older)
            .unwrap()
            .set_len(MAX_BYTES as u64)
            .unwrap();
        cache.store(key(&voice, 100, "new"), &clip(&[0.3]));
        assert!(!older.exists());
        assert!(cache.get(key(&voice, 100, "new")).is_some());
    }
}

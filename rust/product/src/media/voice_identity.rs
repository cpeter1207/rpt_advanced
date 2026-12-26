//! Fingerprint the local voice view when confirming a port selection.
use rpt_advanced_core::config::resources::profiles::public_messages::telemetry::DEFAULT_SPEECH_VOICE;
use rptadv_peer_support::working_files::immutable::artifact_sha256;
use std::{
    env, fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"RPTOGG02";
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
    stamp_runtime(&mut identity, model);
    artifact_sha256(&identity)
}

fn stamp_runtime(identity: &mut Vec<u8>, model: &Path) {
    // An incompatible or missing legacy model can return packaged Amy Low.
    // Include its identity even when the configured file exists.
    let fallback = Path::new(DEFAULT_SPEECH_VOICE);
    if model != fallback {
        stamp_model(identity, fallback);
    }
    let worker =
        env::var_os("RPTADV_SHERPA_WORKER").map_or_else(|| PathBuf::from(WORKER), PathBuf::from);
    stamp_file(identity, &worker);
    if let Some(parent) = worker.parent() {
        for name in [
            "libsherpa-onnx-c-api.so",
            "libonnxruntime.so",
            "libpiper_phonemize_core.so",
        ] {
            stamp_file(identity, &parent.join("sherpa-runtime").join(name));
        }
    }
}

fn stamp_model(identity: &mut Vec<u8>, model: &Path) {
    stamp_file(identity, model);
    let mut json = model.as_os_str().to_os_string();
    json.push(".json");
    stamp_file(identity, Path::new(&json));
    stamp_neighbors(identity, model);
}

fn stamp_neighbors(identity: &mut Vec<u8>, model: &Path) {
    if let Some(parent) = model.parent() {
        for sidecar in ["tokens.txt", "lexicon.txt", "voices.bin"] {
            stamp_file(identity, &parent.join(sidecar));
        }
    }
}

fn stamp_file(identity: &mut Vec<u8>, path: &Path) {
    stamp_entry(identity, path, fs::metadata(path).ok().as_ref());
}

fn stamp_entry(identity: &mut Vec<u8>, path: &Path, entry: Option<&fs::Metadata>) {
    let name = path.as_os_str().as_encoded_bytes();
    identity.extend_from_slice(&(name.len() as u64).to_le_bytes());
    identity.extend_from_slice(name);
    if let Some(metadata) = entry.filter(|entry| entry.is_file()) {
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

/// Preserve the two checked inodes across commit_voice, which consumes the draft.
/// Rename and removal of the spare JSON link may change ctime, not data or mtime.
#[cfg(target_os = "linux")]
pub(super) struct ManagedPair {
    model: (fs::File, fs::Metadata),
    json: (fs::File, fs::Metadata),
}

#[cfg(target_os = "linux")]
impl ManagedPair {
    pub(super) fn pin(
        draft: &rptadv_peer_support::working_files::transaction::VoiceDraft,
    ) -> Option<Self> {
        let pin = |file: &fs::File| Some((file.try_clone().ok()?, file.metadata().ok()?));
        Some(Self {
            model: pin(draft.model())?,
            json: pin(draft.config())?,
        })
    }

    pub(super) fn keys(&self, selector: &Path) -> Option<([u8; 32], [u8; 32])> {
        let committed = |(file, before): &(fs::File, fs::Metadata)| {
            let now = file.metadata().ok()?;
            (now.nlink() == 1
                && now.len() == before.len()
                && now.mtime() == before.mtime()
                && now.mtime_nsec() == before.mtime_nsec())
            .then_some(now)
        };
        let model = committed(&self.model)?;
        let json = committed(&self.json)?;

        // The pending fingerprint must match with these exact same sibling,
        // fallback and helper stamps. Never refresh an external dependency.
        let mut common = Vec::new();
        stamp_neighbors(&mut common, selector);
        stamp_runtime(&mut common, selector);
        let mut config = selector.as_os_str().to_os_string();
        config.push(".json");
        let key = |model, sidecar| {
            let mut bytes = Vec::from(MAGIC.as_slice());
            stamp_entry(&mut bytes, selector, model);
            stamp_entry(&mut bytes, Path::new(&config), Some(sidecar));
            bytes.extend_from_slice(&common);
            artifact_sha256(&bytes)
        };
        Some((key(None, &self.json.1), key(Some(&model), &json)))
    }
}

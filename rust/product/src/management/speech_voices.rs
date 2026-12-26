//! Installed speech models and restart-safe model upload state.
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rpt_advanced_core::config::resources::profiles::public_messages::telemetry::DEFAULT_SPEECH_VOICE;
use rptadv_peer_support::working_files::transaction::{VOICE_DIRECTORY, VOICE_MODEL, VoiceUpload};
use serde::Deserialize;
use std::{
    fs,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const COLLECTION: &str = "/speech/voices/";
const SHERPA: &str = "sherpa";
const SHERPA_ROOT: &str = "/usr/share/rpt-advanced/voices";
const HELPER_ROOT: &str = "/opt/rpt-advanced-tts";
const MODEL_BYTES: u64 = 256 * 1024 * 1024;
const CHUNK_BYTES: usize = 512 * 1024;
const METADATA_BYTES: u64 = 1024 * 1024;
const EXAMPLE_VOICES: &[(&str, &str, &str, &str)] = &[
    ("picotts", "picotts-en-US", "pico-piper", "English (US)"),
    (
        "espeak-ng",
        "espeak-ng-en-US",
        "espeak-ng-speech",
        "English (US)",
    ),
    ("flite", "flite-slt", "flite-slt-helper", "SLT"),
    ("rhvoice", "rhvoice-en-US", "rhvoice-en-US-helper", "SLT"),
    ("dectalk", "dectalk-en-US", "dectalk-piper", "English (US)"),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadRequest {
    name: String,
    bytes: u64,
    model_config: Value,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    name: String,
    bytes: u64,
    sample_rate_hz: u64,
}

struct Voice {
    id: Id,
    provider: &'static str,
    name: String,
    model: PathBuf,
    sample_rate_hz: u64,
    upload: Option<(u64, u64, bool)>,
}

impl Voice {
    fn document(&self, api: &Api) -> Value {
        let relative = format!("{COLLECTION}{}/", self.id);
        let mut links = api.links(&relative, "speech-voice");
        links["up"] = api.href(COLLECTION);
        let mut body = json!({
            "_links":links, "id":self.id.to_string(), "provider":self.provider,
            "name":self.name, "model":self.model, "sample_rate_hz":self.sample_rate_hz,
            "managed":self.upload.is_some(), "ready":self.upload.is_none_or(|(_,_,ready)| ready)
        });
        if let Some((offset, bytes, _)) = self.upload {
            body["offset"] = json!(offset);
            body["bytes"] = json!(bytes);
        }
        body
    }

    fn upload_for_edit(&self) -> Result<(u64, u64, bool), Fault> {
        let Some(upload) = self.upload else {
            return Err(Fault::Forbidden);
        };
        Ok(upload)
    }

    fn from_upload(root: &Path, upload: VoiceUpload) -> Result<Self, Fault> {
        let metadata: Metadata =
            serde_json::from_slice(&upload.metadata).map_err(|_| Fault::Storage)?;
        if upload.offset > metadata.bytes || upload.ready && upload.offset != metadata.bytes {
            return Err(Fault::Storage);
        }
        let id = Id::from(upload.id);
        Ok(Self {
            id,
            provider: SHERPA,
            name: metadata.name,
            model: root
                .join(VOICE_DIRECTORY)
                .join(id.to_string())
                .join(VOICE_MODEL),
            sample_rate_hz: metadata.sample_rate_hz,
            upload: Some((upload.offset, metadata.bytes, upload.ready)),
        })
    }
}

fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn sample_rate(config: &Value) -> Option<u64> {
    config
        .get("audio")?
        .get("sample_rate")?
        .as_u64()
        .filter(|rate| (8_000..=192_000).contains(rate))
}

fn installed_voice(provider: &'static str, name: &str, model: PathBuf) -> Option<Voice> {
    let mut config = model.as_os_str().to_os_string();
    config.push(".json");
    let metadata = fs::File::open(config).ok()?;
    let mut bytes = Vec::new();
    metadata
        .take(METADATA_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > METADATA_BYTES {
        return None;
    }
    let config = rptadv_json::decode_value(&bytes).ok()?;
    if provider == SHERPA {
        let native = model.file_name()?.to_str()?.ends_with(".sherpa.onnx");
        if native && !model.with_file_name("tokens.txt").is_file()
            || !native && config.get("phoneme_id_map")?.as_object()?.is_empty()
        {
            return None;
        }
    }
    let hash = hex(&artifact_sha256(model.to_str()?.as_bytes()));
    let id = format!(
        "{}-{}-8{}-a{}-{}",
        &hash[..8],
        &hash[8..12],
        &hash[13..16],
        &hash[17..20],
        &hash[20..32]
    )
    .parse()
    .ok()?;
    Some(Voice {
        id,
        provider,
        name: name.into(),
        model,
        sample_rate_hz: sample_rate(&config)?,
        upload: None,
    })
}

fn sherpa_models(
    root: &Path,
    voices: &mut Vec<Voice>,
    default_model: &Path,
    include_subdirectories: bool,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for file in entries.flatten() {
        if include_subdirectories && file.file_type().is_ok_and(|kind| kind.is_dir()) {
            sherpa_models(&file.path(), voices, default_model, false);
            continue;
        }
        let name = file.file_name();
        let Some(name) = name.to_str().and_then(|name| {
            name.strip_suffix(".sherpa.onnx")
                .or_else(|| name.strip_suffix(".onnx"))
        }) else {
            continue;
        };
        let model = file.path();
        let name = if model == default_model {
            "Amy Low"
        } else {
            name
        };
        if model.is_file()
            && let Some(voice) = installed_voice(SHERPA, name, model)
        {
            voices.push(voice);
        }
    }
}

fn installed_voices(helpers: &Path, roots: &[&Path], default_model: &Path) -> Vec<Voice> {
    let mut voices = Vec::new();
    for root in roots {
        sherpa_models(root, &mut voices, default_model, true);
    }
    for &(provider, selector, helper, name) in EXAMPLE_VOICES {
        if executable(&helpers.join(helper))
            && (provider != "dectalk" || executable(&helpers.join("dectalk/bin/say")))
            && let Some(voice) =
                installed_voice(provider, name, helpers.join("voices").join(selector))
        {
            voices.push(voice);
        }
    }
    voices.sort_unstable_by(|a, b| {
        (&a.provider, &a.name, &a.model).cmp(&(&b.provider, &b.name, &b.model))
    });
    voices
}

fn installed() -> Vec<Voice> {
    let helpers = Path::new(HELPER_ROOT);
    installed_voices(
        helpers,
        &[
            Path::new(SHERPA_ROOT),
            &helpers.join("voices"),
            Path::new("/usr/lib/piper-tts/voices"),
            Path::new("/usr/share/piper-voices"),
        ],
        Path::new(DEFAULT_SPEECH_VOICE),
    )
}

fn upload_model_available(model: &Path) -> bool {
    model.is_file() && model.with_file_name("tokens.txt").is_file()
}

pub(super) fn installed_upload_support() -> bool {
    upload_model_available(Path::new(DEFAULT_SPEECH_VOICE))
}

fn parsed(body: &[u8]) -> Result<Value, Fault> {
    rptadv_json::decode_value(body).map_err(|_| Fault::Malformed)
}

// Apply the on-disk sidecar bound after encoding. The admitted JSON can be
// more compact than its serialized form.
fn model_config_bytes(config: &Value) -> Result<Vec<u8>, Fault> {
    let bytes = serde_json::to_vec(config).map_err(|_| Fault::Invalid)?;
    if bytes.len() as u64 > METADATA_BYTES {
        return Err(Fault::TooLarge);
    }
    Ok(bytes)
}

fn chunk(req: &AdmittedRequest) -> Result<(u64, Vec<u8>), Fault> {
    let body = parsed(req.body.as_bytes())?;
    let (offset, data) = if req.method == Method::PATCH {
        let Some([test, add]) = body.as_array().map(Vec::as_slice) else {
            return Err(Fault::Invalid);
        };
        if test["op"] != "test"
            || test["path"] != "/offset"
            || add["op"] != "add"
            || add["path"] != "/chunk"
        {
            return Err(Fault::Invalid);
        }
        (&test["value"], &add["value"])
    } else {
        (
            &body["configuration"]["offset"],
            &body["configuration"]["chunk"],
        )
    };
    let offset = offset.as_u64().ok_or(Fault::Invalid)?;
    let data = data.as_str().ok_or(Fault::Invalid)?;
    if data.len() > CHUNK_BYTES.div_ceil(3) * 4 {
        return Err(Fault::TooLarge);
    }
    let bytes = STANDARD.decode(data).map_err(|_| Fault::Invalid)?;
    if bytes.len() > CHUNK_BYTES {
        return Err(Fault::TooLarge);
    }
    Ok((offset, bytes))
}

fn references_model(
    manifest: &crate::configuration_manifest::LoadedPublicManifest,
    model: &Path,
) -> Result<bool, Fault> {
    let canonical = model.canonicalize().ok();
    for (_, bytes) in manifest.verified_objects() {
        let obj = rptadv_json::decode_value(bytes).map_err(|_| Fault::Storage)?;
        let fields = &obj["configuration"]["speech"];
        for name in ["voice", "model"] {
            if let Some(path) = fields[name].as_str().map(Path::new)
                && (path == model
                    || canonical.as_ref().is_some_and(|current| {
                        path.canonicalize().is_ok_and(|used| used == *current)
                    }))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) struct VoiceRequests {
    send: Option<SyncSender<AdmittedRequest>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl VoiceRequests {
    pub(super) fn start<R: Runtime>(backend: Arc<Backend<R>>) -> Result<Self, Fault> {
        let (send, receive) = mpsc::sync_channel(2);
        let worker = thread::Builder::new()
            .name("rpt-speech-voices".into())
            .spawn(move || {
                while let Ok(req) = receive.recv() {
                    #[cfg(test)]
                    backend.runtime.voice_request_wait(false, &backend.stopping);
                    if backend.stopping.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    backend.process(req);
                }
            })
            .map_err(|_| Fault::Unavailable)?;
        Ok(Self {
            send: Some(send),
            worker: Some(worker),
        })
    }

    pub(super) fn submit(
        &self,
        req: AdmittedRequest,
    ) -> Result<(), Box<TrySendError<AdmittedRequest>>> {
        self.send
            .as_ref()
            .expect("running voice worker")
            .try_send(req)
            .map_err(Box::new)
    }

    pub(super) fn stop(&mut self) {
        self.send.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for VoiceRequests {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The dedicated voice request thread waits for a status only. No model path,
/// speech request, playback origin or local provider is needed by Product.
pub(super) fn verify_draft(
    model: &fs::File,
    config: &fs::File,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Fault> {
    if cancelled() {
        return Err(Fault::Unavailable);
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (model, config);
        Err(Fault::Unavailable)
    }
    #[cfg(target_os = "linux")]
    {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .map_err(|_| Fault::Unavailable)?;
        let work = rptadv_media_ipc::probe_speech_upload(
            Path::new(crate::media::speech_control::ENDPOINT),
            model.try_clone().map_err(|_| Fault::Unavailable)?,
            config.try_clone().map_err(|_| Fault::Unavailable)?,
            Duration::from_secs(45),
        );
        runtime.block_on(trial_result(work, cancelled))
    }
}

#[cfg(target_os = "linux")]
async fn trial_result(
    work: impl std::future::Future<Output = std::io::Result<rptadv_media_ipc::SpeechProbeStatus>>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Fault> {
    use rptadv_media_ipc::SpeechProbeStatus;
    tokio::pin!(work);
    while !cancelled() {
        tokio::select! {
            result = &mut work => return match result {
                _ if cancelled() => Err(Fault::Unavailable),
                Ok(SpeechProbeStatus::Valid) => Ok(()),
                Ok(SpeechProbeStatus::Invalid) => Err(Fault::Invalid),
                Ok(SpeechProbeStatus::Unavailable) | Err(_) => Err(Fault::Unavailable),
            },
            _ = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
    }
    Err(Fault::Unavailable)
}

#[cfg(test)]
pub(crate) fn probe(
    media: &crate::media::NativeMediaPreparer,
    model: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Fault> {
    use rpt_advanced_core::media::{Cancellation, SpeechRequest};
    if cancelled() {
        return Err(Fault::Unavailable);
    }
    let cancellation = Cancellation::default();
    let mut stream = media
        .open_speech_stream(&SpeechRequest {
            text: "Test.",
            model,
            speed_percent: 100,
            level_db: 0,
            cancellation: &cancellation,
        })
        .map_err(|_| Fault::Invalid)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut samples = [0.0; 128];
    if stream
        .read(&mut samples, &|| cancelled() || Instant::now() >= deadline)
        .is_ok_and(|count| count != 0)
    {
        Ok(())
    } else {
        Err(Fault::Invalid)
    }
}

impl<R: Runtime> Backend<R> {
    fn voice(&self, guard: &EditGuard<'_>, id: Id) -> Result<Voice, Fault> {
        if let Some(upload) = guard
            .voice_upload(id.uuid(), METADATA_BYTES)
            .map_err(lock_error)?
        {
            Voice::from_upload(&self.store.path, upload)
        } else {
            installed()
                .into_iter()
                .find(|voice| voice.id == id)
                .ok_or(Fault::Missing)
        }
    }

    pub(super) fn speech_voice_request(
        &self,
        req: &AdmittedRequest,
        route: &Route,
        params: Parameters<'_>,
    ) -> Result<Response<Vec<u8>>, Fault> {
        let _foreground = (req.method != Method::GET)
            .then(|| self.runtime.user_activity())
            .flatten();
        let guard = self.store.files.try_edit().map_err(lock_error)?;
        let reply = |voice: Voice, status| {
            let document = voice.document(&self.api);
            let href = document["_links"]["self"]["href"]
                .as_str()
                .expect("voice link");
            let tag = validator(href, "", &document);
            let location = href.parse().expect("canonical voice path");
            let mut result = response(status, document, Some(route), "application/hal+json");
            result
                .headers_mut()
                .insert("etag", tag.parse().expect("voice validator"));
            if status == StatusCode::CREATED {
                result.headers_mut().insert("location", location);
            }
            result
        };
        if req.method == Method::GET {
            if let Some(id) = params.request {
                return Ok(reply(self.voice(&guard, id)?, StatusCode::OK));
            }
            let mut voices = installed();
            for voice in guard.voice_uploads(METADATA_BYTES).map_err(lock_error)? {
                voices.push(Voice::from_upload(&self.store.path, voice)?);
            }
            let items = voices
                .iter()
                .map(|voice| voice.document(&self.api))
                .collect::<Vec<_>>();
            let mut links = self.api.links(COLLECTION, "speech-voices");
            links["up"] = self.api.href("/");
            links["item"] = json!(
                items
                    .iter()
                    .map(|item| &item["_links"]["self"])
                    .collect::<Vec<_>>()
            );
            let body = json!({"_links":links, "_embedded":{"item":items},
                "upload_supported":self.runtime.supports_speech_model_uploads()});
            let tag = validator(req.target.as_str(), "", &body);
            let mut result = response(StatusCode::OK, body, Some(route), "application/hal+json");
            result
                .headers_mut()
                .insert("etag", tag.parse().expect("voice collection validator"));
            return Ok(result);
        }
        self.store.check_writer(&guard, None)?;
        let writer = self.store.writer.read().expect("store writer lifetime");
        let lease = &writer.as_ref().ok_or(Fault::Conflict)?.lease;
        if req.method == Method::POST {
            if !self.runtime.supports_speech_model_uploads() {
                return Err(Fault::Unavailable);
            }
            let body = parsed(req.body.as_bytes())?;
            let upload: UploadRequest = serde_json::from_value(body["configuration"].clone())
                .map_err(|_| Fault::Invalid)?;
            if !(1..=63).contains(&upload.name.chars().count())
                || upload.name.contains('\0')
                || upload.bytes == 0
            {
                return Err(Fault::Invalid);
            }
            if upload.bytes > MODEL_BYTES {
                return Err(Fault::TooLarge);
            }
            let sample_rate_hz = sample_rate(&upload.model_config).ok_or(Fault::Invalid)?;
            let metadata = serde_json::to_vec(&Metadata {
                name: upload.name,
                bytes: upload.bytes,
                sample_rate_hz,
            })
            .map_err(|_| Fault::Invalid)?;
            let config = model_config_bytes(&upload.model_config)?;
            let id = fresh()?;
            guard
                .create_voice(lease, id.uuid(), &metadata, &config)
                .map_err(install_fault)?;
            return Ok(reply(self.voice(&guard, id)?, StatusCode::CREATED));
        }
        let id = params.request.ok_or(Fault::Missing)?;
        let voice = self.voice(&guard, id)?;
        let document = voice.document(&self.api);
        require(&req.headers, &validator(req.target.as_str(), "", &document))?;
        let (offset, size, ready) = voice.upload_for_edit()?;
        if req.method == Method::DELETE {
            let selected = Transaction::new(&guard, self.store.limits)
                .with_write_key(&self.key)
                .inspect()?;
            if selected.status != StartupStatus::Ready
                || selected.bookkeeping_fault
                || references_model(&selected.desired, &voice.model)?
            {
                return Err(Fault::Conflict);
            }
            guard
                .remove_voice(lease, id.uuid())
                .map_err(install_fault)?;
            return Ok(Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(Vec::new())
                .expect("empty response"));
        }
        if ready {
            return Err(Fault::Conflict);
        }
        let (expected, bytes) = chunk(req)?;
        if expected != offset {
            return Err(Fault::PreconditionFailed);
        }
        let complete = guard
            .append_voice(lease, id.uuid(), offset, size, &bytes)
            .map_err(install_fault)?;
        if !complete {
            return Ok(reply(self.voice(&guard, id)?, StatusCode::OK));
        }
        // Other requests may proceed while the companion probes the pinned
        // files. Revalidate their exact versions before promotion.
        let draft = guard
            .open_voice_draft(lease, id.uuid(), size)
            .map_err(install_fault)?;
        drop(writer);
        drop(guard);
        self.runtime
            .verify_speech_model(draft.model(), draft.config(), &|| {
                self.stopping.load(std::sync::atomic::Ordering::Acquire)
            })?;
        #[cfg(test)]
        self.runtime.voice_request_wait(true, &self.stopping);
        #[cfg(target_os = "linux")]
        let mut promotion = self
            .promotions
            .get()
            .map(|publisher| publisher.prepare(&voice.model, &draft));
        let guard = self.store.files.try_edit().map_err(lock_error)?;
        self.store.check_writer(&guard, None)?;
        let writer = self.store.writer.read().expect("store writer lifetime");
        let lease = &writer.as_ref().ok_or(Fault::Conflict)?.lease;
        if self.stopping.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Fault::Unavailable);
        }
        #[cfg(target_os = "linux")]
        if let Some(promotion) = &mut promotion {
            promotion.withdraw();
        }
        let committed = guard.commit_voice(lease, draft);
        // Readback can fail independently of durable publication.
        let promoted = committed
            .map_err(install_fault)
            .and_then(|()| self.voice(&guard, id));
        drop(writer);
        drop(guard);
        #[cfg(test)]
        self.runtime.voice_committed_wait(&self.stopping);
        #[cfg(target_os = "linux")]
        if let Some(promotion) = promotion
            && !self.stopping.load(std::sync::atomic::Ordering::Acquire)
        {
            promotion.finish(committed);
        }
        Ok(reply(promoted?, StatusCode::OK))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn stopping_after_draft_admission_cancels_before_the_first_probe_poll() {
        // Like the disconnected HTTP review, these read-only handles must
        // never be sent. Cancellation wins after the initial admission check.
        let unused = fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let checks = std::cell::Cell::new(0);
        let result = verify_draft(&unused, &unused, &|| {
            checks.set(checks.get() + 1);
            checks.get() > 1
        });
        assert_eq!(result, Err(Fault::Unavailable));
        assert_eq!(checks.get(), 2);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn administrative_trial_only_accepts_a_live_valid_receipt() {
        use rptadv_media_ipc::SpeechProbeStatus::*;
        use std::{cell::Cell, future::ready, task::Poll};

        for (status, expected) in [
            (Valid, Ok(())),
            (Invalid, Err(Fault::Invalid)),
            (Unavailable, Err(Fault::Unavailable)),
        ] {
            assert_eq!(trial_result(ready(Ok(status)), &|| false).await, expected);
        }
        let lost = ready(Err(std::io::ErrorKind::BrokenPipe.into()));
        assert_eq!(trial_result(lost, &|| false).await, Err(Fault::Unavailable));
        let stopping = Cell::new(false);
        let late = async {
            stopping.set(true);
            Ok(Valid)
        };
        assert_eq!(
            trial_result(late, &|| stopping.get()).await,
            Err(Fault::Unavailable)
        );
        stopping.set(false);
        let silent = std::future::poll_fn(|_| {
            stopping.set(true);
            Poll::Pending
        });
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            trial_result(silent, &|| stopping.get()),
        )
        .await
        .unwrap();
        assert_eq!(result, Err(Fault::Unavailable));
    }

    #[test]
    fn upload_sidecar_limit_counts_serialized_bytes_including_non_ascii_text() {
        let mut config = json!({"audio":{"sample_rate":16000}, "description":"é"});
        let available = METADATA_BYTES as usize - serde_json::to_vec(&config).unwrap().len();
        config["description"] = Value::String(format!("é{}", "x".repeat(available)));
        let bytes = model_config_bytes(&config).unwrap();
        assert_eq!(bytes.len() as u64, METADATA_BYTES);
        assert_eq!(parsed(&bytes).unwrap(), config);

        config["description"] = Value::String(format!("é{}", "x".repeat(available + 1)));
        assert!(matches!(model_config_bytes(&config), Err(Fault::TooLarge)));
    }

    #[test]
    fn voice_installation_failures_keep_distinct_recovery_options() {
        for (error, fault) in [
            (InstallError::Conflict, Fault::Conflict),
            (InstallError::Limits, Fault::TooLarge),
            (InstallError::DurabilityUnknown, Fault::DurabilityUnknown),
            (InstallError::Io, Fault::Storage),
        ] {
            assert_eq!(install_fault(error), fault, "{error:?}");
        }
    }

    #[test]
    fn voice_upload_reports_only_consistent_committed_sizes() {
        let id = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
        let metadata = br#"{"name":"Example","bytes":8,"sample_rate_hz":16000}"#;
        let root = Path::new("/fixture");
        let upload = |metadata: &[u8], offset, ready| VoiceUpload {
            id,
            metadata: metadata.to_vec(),
            offset,
            ready,
        };
        for (offset, ready) in [(9, false), (7, true), (9, true)] {
            assert!(matches!(
                Voice::from_upload(root, upload(metadata, offset, ready)),
                Err(Fault::Storage)
            ));
        }
        assert!(matches!(
            Voice::from_upload(root, upload(b"[]", 0, false)),
            Err(Fault::Storage)
        ));
        for (offset, ready) in [(7, false), (8, false), (8, true)] {
            let voice = Voice::from_upload(root, upload(metadata, offset, ready)).unwrap();
            assert_eq!(voice.id.uuid(), id);
            assert_eq!(voice.upload_for_edit(), Ok((offset, 8, ready)));
            assert_eq!(
                voice.model,
                root.join(VOICE_DIRECTORY)
                    .join(id.to_string())
                    .join(VOICE_MODEL)
            );
        }
    }

    #[test]
    fn speech_catalog_lists_sherpa_and_helpers_without_piper() {
        let root = std::env::temp_dir().join(format!("rpt-sherpa-voices-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let voices = root.join("voices");
        let packaged = voices.join("amy-low");
        fs::create_dir_all(&packaged).unwrap();
        let amy = packaged.join("amy-low.sherpa.onnx");
        assert!(!upload_model_available(&amy));
        fs::write(&amy, b"model fixture").unwrap();
        fs::write(
            amy.with_extension("onnx.json"),
            br#"{"audio":{"sample_rate":22050}}"#,
        )
        .unwrap();
        assert!(!upload_model_available(&amy));
        fs::write(packaged.join("tokens.txt"), b"a 0\n").unwrap();
        assert!(upload_model_available(&amy));

        let nested = voices.join("native");
        fs::create_dir_all(&nested).unwrap();
        let native = nested.join("native.sherpa.onnx");
        fs::write(&native, b"model fixture").unwrap();
        fs::write(nested.join("tokens.txt"), b"a 0\n").unwrap();
        fs::write(
            native.with_extension("onnx.json"),
            br#"{"audio":{"sample_rate":16000}}"#,
        )
        .unwrap();
        let model_directory = nested.join("samples.onnx");
        fs::create_dir(&model_directory).unwrap();
        fs::write(
            model_directory.with_extension("onnx.json"),
            br#"{"audio":{"sample_rate":22050},"phoneme_id_map":{"a":[0]}}"#,
        )
        .unwrap();
        let legacy = voices.join("legacy.onnx");
        fs::write(&legacy, b"model fixture").unwrap();
        fs::write(
            legacy.with_extension("onnx.json"),
            br#"{"audio":{"sample_rate":22050},"phoneme_id_map":{"a":[0]}}"#,
        )
        .unwrap();
        let incompatible = voices.join("incompatible.onnx");
        fs::write(&incompatible, b"model fixture").unwrap();
        fs::write(
            incompatible.with_extension("onnx.json"),
            br#"{"audio":{"sample_rate":22050}}"#,
        )
        .unwrap();
        for (relative, config) in [
            (
                "empty-map.onnx",
                br#"{"audio":{"sample_rate":22050},"phoneme_id_map":{}}"#.as_slice(),
            ),
            (
                "bad-rate.onnx",
                br#"{"audio":{"sample_rate":7999},"phoneme_id_map":{"a":[0]}}"#.as_slice(),
            ),
            (
                "missing-tokens.sherpa.onnx",
                br#"{"audio":{"sample_rate":16000}}"#.as_slice(),
            ),
        ] {
            let model = voices.join(relative);
            fs::write(&model, b"model fixture").unwrap();
            fs::write(model.with_extension("onnx.json"), config).unwrap();
        }
        let oversized = voices.join("oversized.onnx");
        fs::write(&oversized, b"model fixture").unwrap();
        let oversized_config = fs::File::create(oversized.with_extension("onnx.json")).unwrap();
        oversized_config.set_len(METADATA_BYTES + 1).unwrap();
        let helper = root.join("flite-slt-helper");
        fs::write(&helper, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            voices.join("flite-slt.json"),
            br#"{"audio":{"sample_rate":16000}}"#,
        )
        .unwrap();
        fs::create_dir(root.join("pico-piper")).unwrap();
        fs::write(
            voices.join("picotts-en-US.json"),
            br#"{"audio":{"sample_rate":16000}}"#,
        )
        .unwrap();

        let launcher = root.join("dectalk-piper");
        let engine = root.join("dectalk/bin/say");
        let metadata = voices.join("dectalk-en-US.json");
        fs::create_dir_all(engine.parent().unwrap()).unwrap();
        fs::write(&launcher, b"").unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&engine, b"").unwrap();
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&metadata, br#"{"audio":{"sample_rate":11025}}"#).unwrap();
        let dectalk = || {
            installed_voices(&root, &[&voices], &amy)
                .into_iter()
                .find(|voice| voice.provider == "dectalk")
        };
        assert!(dectalk().is_none());

        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700)).unwrap();
        let choice = dectalk().unwrap();
        assert_eq!(choice.name, "English (US)");
        assert_eq!(choice.model, voices.join("dectalk-en-US"));
        assert_eq!(choice.sample_rate_hz, 11025);

        fs::remove_file(metadata).unwrap();
        let choices = installed_voices(&root, &[&voices], &amy);
        fs::remove_dir_all(root).unwrap();
        let rendered = choices
            .iter()
            .map(|voice| (voice.provider, voice.name.as_str(), voice.sample_rate_hz))
            .collect::<Vec<_>>();
        assert_eq!(
            rendered,
            [
                ("flite", "SLT", 16000),
                ("sherpa", "Amy Low", 22050),
                ("sherpa", "legacy", 22050),
                ("sherpa", "native", 16000),
            ]
        );
        let voice = choices.iter().find(|voice| voice.model == native).unwrap();
        let document = voice.document(&Api::new("/review/v1").unwrap());
        assert_eq!(document["managed"], false);
        assert_eq!(voice.upload_for_edit(), Err(Fault::Forbidden));
        assert_eq!(document["ready"], true);
        assert!(document.get("offset").is_none());
    }
}

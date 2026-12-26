//! Shared provisioned startup for native and Asterisk service owners.
use super::*;
use crate::management::{
    Coordinator, ManagedStore, ProfileInputs,
    native::NativeRuntime,
    webrtc_session::{Provider, gateway::Setup},
};
use rpt_advanced_core::config::resources::candidate::ResourceId;
use rptadv_peer_support::{
    https::{CoordinatorInbox, StationIngress, StationListener, TransportProfile},
    sealed_records::KeyId,
    working_files::{CaptureLimits, WorkingFiles},
};
use serde::Deserialize;
use std::{
    ffi::OsStr,
    net::IpAddr,
    os::unix::fs::MetadataExt,
    path::{Component, PathBuf},
};

const LIMIT: usize = 64 * 1024;
const STORE_LIMITS: CaptureLimits = CaptureLimits {
    max_paths: 32_768,
    max_path_bytes: 1024,
    max_file_bytes: 4 * 1024 * 1024,
    max_total_bytes: 64 * 1024 * 1024,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provisioning {
    store_path: PathBuf,
    #[serde(default)]
    access: Option<crate::management::access::AccessProvisioning>,
    #[serde(default)]
    voice_messaging: VoiceStoragePolicy,
    store_uuid: String,
    write_key_id: String,
    #[serde(default)]
    webrtc_bind_address: Option<IpAddr>,
    #[serde(default)]
    webrtc_turn_credential: Option<String>,
    #[serde(flatten)]
    tls: TransportProfile,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct VoiceStoragePolicy {
    retention_days: Option<u32>,
}

impl VoiceStoragePolicy {
    fn limits(&self) -> crate::voice_storage::Limits {
        crate::voice_storage::Limits {
            retention_ms: self
                .retention_days
                .filter(|days| *days > 0)
                .map(|days| u64::from(days) * 86_400_000),
            ..Default::default()
        }
    }
}

impl Provisioning {
    fn decode(bytes: &[u8]) -> Result<Self, RuntimeError> {
        if bytes.len() > LIMIT {
            return Err(RuntimeError::Preparation);
        }
        let value = rptadv_json::decode_value(bytes).map_err(|_| RuntimeError::Preparation)?;
        let input: Self = serde_json::from_value(value).map_err(|_| RuntimeError::Preparation)?;
        if !input.store_path.is_absolute()
            || input
                .store_path
                .components()
                .any(|p| p == Component::ParentDir)
            || input.access.as_ref().is_some_and(|config| !config.valid())
            || !input.tls.valid()
            || input
                .webrtc_bind_address
                .is_some_and(|ip| ip.is_unspecified() || ip.is_multicast())
            || (input.webrtc_turn_credential.is_some() && input.webrtc_bind_address.is_none())
        {
            return Err(RuntimeError::Preparation);
        }
        Ok(input)
    }

    fn validate_webrtc_credential_name(&self) -> Result<(), RuntimeError> {
        if let Some(id) = &self.webrtc_turn_credential {
            KeyId::new(id).map_err(|_| RuntimeError::Preparation)?;
        }
        Ok(())
    }

    fn webrtc_setup(
        &self,
        station: std::sync::Weak<Engine>,
    ) -> Result<Option<Setup>, RuntimeError> {
        self.validate_webrtc_credential_name()?;
        Ok(self.webrtc_bind_address.map(|bind| Setup {
            station,
            bind,
            turn: self.webrtc_turn_credential.clone(),
        }))
    }

    fn listener(
        &self,
        socket: &Path,
        lookup: fn(&str) -> std::io::Result<u32>,
    ) -> Result<(StationListener, CoordinatorInbox), RuntimeError> {
        let uid = lookup("rpt-advanced-api").map_err(|_| RuntimeError::Preparation)?;
        let trust = self
            .tls
            .station_trust()
            .map_err(|_| RuntimeError::Preparation)?;
        StationIngress::bind(socket, uid, Arc::new(trust)).map_err(|_| RuntimeError::Preparation)
    }
}

// Keep derived PCM beside the managed store in the provisioned service state.
// Unmatched environments keep the existing in-memory cache.
fn speech_cache_directory(store: &Path, state_directories: &OsStr) -> Option<PathBuf> {
    let parent = store
        .parent()
        .filter(|path| path.is_absolute() && path.parent().is_some())?;
    let cache = parent.join("speech-cache");
    (store != cache && std::env::split_paths(state_directories).any(|state| state == parent))
        .then_some(cache)
}

// An explicitly provisioned host directory must have the same protections as
// the appliance's default. A bad override never falls back to another socket.
fn station_socket(directory: Option<&OsStr>, uid: u32) -> Option<PathBuf> {
    let Some(directory) = directory else {
        return Some(PathBuf::from("/run/rpt-advanced-control/api.sock"));
    };
    let components = directory.as_encoded_bytes().strip_prefix(b"/")?;
    if components
        .split(|byte| *byte == b'/')
        .any(|part| part.is_empty() || matches!(part, b"." | b".."))
    {
        return None;
    }
    let directory = Path::new(directory);
    let metadata = std::fs::symlink_metadata(directory).ok()?;
    if !metadata.is_dir()
        || metadata.uid() != uid
        || metadata.mode() & 0o022 != 0
        || directory.canonicalize().ok()?.as_path() != directory
    {
        return None;
    }
    Some(directory.join("api.sock"))
}

/// Validate the provisioned service and its verified selected generation without binding
/// the listener, taking a writer lease, editing the store, or opening a physical device.
fn check(bytes: &[u8]) -> Result<crate::management::PreparedConfiguration, RuntimeError> {
    use crate::configuration_transaction::{StartupStatus, Transaction};
    let config = Provisioning::decode(bytes)?;
    config
        .tls
        .station_trust()
        .map_err(|_| RuntimeError::Preparation)?;
    config.validate_webrtc_credential_name()?;
    let expected: ResourceId = config
        .store_uuid
        .parse()
        .map_err(|_| RuntimeError::Preparation)?;
    let key = KeyId::new(&config.write_key_id).map_err(|_| RuntimeError::Preparation)?;
    let store = WorkingFiles::open(&config.store_path)
        .map_err(|_| RuntimeError::Preparation)?
        .with_identity(expected.uuid());
    let guard = store.try_edit().map_err(|_| RuntimeError::Busy)?;
    let selected = Transaction::new(&guard, STORE_LIMITS)
        .with_write_key(&key)
        .inspect()
        .map_err(|_| RuntimeError::Preparation)?;
    // This handle only inspects the store. A Ready inspection already requires
    // the selected generation and its working files to have a settled journal.
    if selected.status != StartupStatus::Ready {
        return Err(RuntimeError::Preparation);
    }
    let mut graph = crate::management::graph::Graph::selected(&selected.desired);
    let manifest;
    let candidate = if graph
        .migrate_radio_interface()
        .map_err(|_| RuntimeError::Preparation)?
    {
        let id = crate::management::graph::fresh().map_err(|_| RuntimeError::Preparation)?;
        manifest = graph.manifest(id).map_err(|_| RuntimeError::Preparation)?;
        graph
            .assemble(&manifest)
            .map_err(|_| RuntimeError::Preparation)?
    } else {
        selected
            .desired
            .assemble_candidate()
            .map_err(|_| RuntimeError::Preparation)?
    };
    let prepared = crate::management::PreparedConfiguration::prepare(
        &candidate,
        crate::schedule_zone::capture().as_deref(),
        &ProfileInputs::installed(),
    )
    .map_err(|_| RuntimeError::Preparation)?;
    Ok(prepared)
}

/// Start the checked JSON management service with host-owned immutable provider descriptors.
/// An admitted service retains its writer lease through successful stop and drain.
///
/// # Safety
/// The caller owns every descriptor and all code and contexts reachable from them through
/// successful stop. The input is a readable JSON span for this synchronous call.
unsafe extern "C" fn start_management(
    host: *const abi::rptadv_host_services_v11,
    control: *const ControlDescriptor,
    file: *const FileDescriptor,
    speech: *const SpeechDescriptor,
    provisioning: *const std::ffi::c_char,
    length: usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| -> Result<i32, RuntimeError> {
        if length > LIMIT {
            return Err(RuntimeError::Preparation);
        }
        // SAFETY: the caller retains the complete input span for this call.
        let config = Provisioning::decode(unsafe { input(provisioning, length)? }.as_bytes())?;
        let identity: ResourceId = config
            .store_uuid
            .parse()
            .map_err(|_| RuntimeError::Preparation)?;
        let key = KeyId::new(&config.write_key_id).map_err(|_| RuntimeError::Preparation)?;
        let mut selected = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if selected.is_some() {
            return Err(RuntimeError::Busy);
        }
        let store = Arc::new(ManagedStore::open(
            &config.store_path,
            identity,
            STORE_LIMITS,
        )?);
        let socket = station_socket(
            std::env::var_os("RPT_ADVANCED_STATION_RUNTIME_DIRECTORY").as_deref(),
            rptadv_station_ipc::service_uid(),
        )
        .ok_or(RuntimeError::Preparation)?;
        let (listener, mut inbox) =
            config.listener(&socket, rptadv_station_ipc::local_service_uid)?;
        let access = config
            .access
            .as_ref()
            .map(|input| Arc::new(crate::management::access::Access::new(input.clone())));
        // Keep mutable recordings outside the accepted configuration transaction directory.
        let voicemail = Arc::new(
            crate::voice_storage::VoiceStore::open(
                store.voice_root(),
                config.voice_messaging.limits(),
            )
            .map_err(|_| RuntimeError::Preparation)?,
        );
        let speech_cache = std::env::var_os("STATE_DIRECTORY")
            .and_then(|directories| speech_cache_directory(&config.store_path, &directories));
        // SAFETY: the frontend retains these matched descriptors until confirmed shutdown.
        let engine = unsafe {
            Engine::start_management(
                Arc::clone(&store),
                host,
                control,
                file,
                speech,
                speech_cache,
            )?
        };
        let service: Result<(), RuntimeError> = (|| {
            let runtime_voice = Arc::clone(&voicemail);
            let runtime_access = access.clone();
            let promotions = engine.run(move |host| {
                host.install_voice_services(runtime_voice, runtime_access);
                Ok(host.media.speech_selection.promotions())
            })?;
            engine.start_ticker()?;
            engine.start_domain_observer();
            let webrtc = config
                .webrtc_setup(Arc::downgrade(&engine))?
                .map(Provider::Gateway);
            let runtime = Arc::new(NativeRuntime::new(Arc::clone(&engine)));
            let coordinator = if access.is_some() || webrtc.is_some() {
                Coordinator::for_service_with_access(
                    store,
                    key,
                    runtime,
                    ProfileInputs::installed(),
                    webrtc,
                    access,
                    Some(voicemail),
                )
            } else {
                Coordinator::for_service(store, key, runtime, ProfileInputs::installed())
            }
            .map_err(|_| RuntimeError::Preparation)?;
            coordinator.install_voice_promotions(promotions);
            engine.start_station_channels(coordinator.station_writer());
            let recorded_announcements = coordinator.announcement_publisher();
            engine.run(move |host| {
                host.install_voice_announcement_publisher(recorded_announcements);
                Ok(())
            })?;
            *engine
                .management_state
                .reload
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(coordinator.host_reload());
            let station = Arc::clone(&engine);
            let worker = std::thread::Builder::new()
                .name("rpt-management-http".into())
                .spawn(move || {
                    while station.accepting.load(Ordering::Acquire) {
                        coordinator.report_listener_events(listener.take_diagnostics().events());
                        if !coordinator.poll(&mut inbox) {
                            std::thread::park_timeout(std::time::Duration::from_millis(2));
                        }
                    }
                    drop(listener);
                    drop(coordinator);
                })
                .map_err(|_| RuntimeError::Preparation)?;
            engine
                .jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(worker);
            Ok(())
        })();
        if service.is_ok() {
            *selected = Some(engine);
            Ok(0)
        } else if engine.stop() {
            Ok(-1)
        } else {
            *selected = Some(engine);
            Ok(-2)
        }
    }))
    .ok()
    .and_then(Result::ok)
    .unwrap_or(-1)
}

static MANAGEMENT_DESCRIPTOR: abi::rptadv_product_management_v1 =
    abi::rptadv_product_management_v1 {
        struct_size: size_of::<abi::rptadv_product_management_v1>() as u32,
        abi_version: 1,
        capability: *b"rptadv.mgmt1\0\0\0\0",
        start: Some(start_management),
    };

/// Return immutable management startup metadata. The managed owner uses the matched product lifecycle table.
#[unsafe(no_mangle)]
pub extern "C" fn rptadv_product_management_descriptor_v1()
-> *const abi::rptadv_product_management_v1 {
    &MANAGEMENT_DESCRIPTOR
}

/// Validate one managed selection before synchronously visiting its public registered ports.
unsafe extern "C" fn inspect_managed(
    document: *const std::ffi::c_char,
    length: usize,
    port: abi::rptadv_managed_port_sink_v1,
    context: *mut std::ffi::c_void,
    diagnostic: abi::rptadv_text_sink_v1,
    diagnostic_context: *mut std::ffi::c_void,
) -> i32 {
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<(), RuntimeError> {
        if length > LIMIT {
            return Err(RuntimeError::Preparation);
        }
        // SAFETY: the caller retains the complete synchronous document span.
        let prepared = check(unsafe { input(document, length)? }.as_bytes())?;
        for warning in prepared.diagnostics() {
            if let Some(sink) = diagnostic {
                let message = format!("{warning:?}");
                // SAFETY: the diagnostic and its context are borrowed synchronously.
                unsafe {
                    sink(diagnostic_context, message.as_ptr().cast(), message.len());
                }
            }
        }
        if let Some(sink) = port {
            let domain = prepared.runtime();
            for (key, id) in domain.registry.port_keys() {
                let scope =
                    rpt_advanced_core::config::resources::candidate::ResourceScope::Port(id);
                let enabled = domain
                    .scopes
                    .get(&scope)
                    .ok_or(RuntimeError::Preparation)?
                    .metadata
                    .enabled;
                let key = key.as_str();
                // SAFETY: both spans and the supplied callback context remain live for this call.
                if unsafe {
                    sink(
                        context,
                        id.uuid().as_bytes().as_ptr(),
                        key.as_ptr().cast(),
                        key.len(),
                        u32::from(enabled),
                    )
                } != 0
                {
                    return Err(RuntimeError::Rejected);
                }
            }
        }
        Ok(())
    }));
    if matches!(result, Ok(Ok(()))) {
        0
    } else {
        if let Some(sink) = diagnostic {
            let message = if matches!(result, Ok(Err(RuntimeError::Rejected))) {
                "configuration visitor rejected a registered port"
            } else {
                "service provisioning or selected configuration is invalid"
            };
            // SAFETY: this static message and the borrowed diagnostic context are valid through the call.
            unsafe {
                sink(diagnostic_context, message.as_ptr().cast(), message.len());
            }
        }
        -1
    }
}
static INSPECTION: abi::rptadv_product_inspection_v1 = abi::rptadv_product_inspection_v1 {
    struct_size: size_of::<abi::rptadv_product_inspection_v1>() as u32,
    abi_version: 1,
    capability: *b"rptadv.inspect1\0",
    inspect: Some(inspect_managed),
};

/// Return the read-only managed inspection API independently of the two frozen product tables.
#[unsafe(no_mangle)]
pub extern "C" fn rptadv_product_inspection_descriptor_v1()
-> *const abi::rptadv_product_inspection_v1 {
    &INSPECTION
}

#[cfg(test)]
pub(crate) fn private_poll<R: crate::management::Runtime>(
    bytes: &[u8],
    socket: &Path,
) -> impl FnMut(&Coordinator<R>) -> bool + use<R> {
    let config = Provisioning::decode(bytes).unwrap();
    let lookup = |account: &str| {
        assert_eq!(account, "rpt-advanced-api");
        Ok(rptadv_station_ipc::service_uid())
    };
    assert!(
        config
            .listener(socket, |_| Err(std::io::ErrorKind::NotFound.into()))
            .is_err()
    );
    let (endpoint, mut inbox) = config.listener(socket, lookup).unwrap();
    assert!(config.listener(socket, lookup).is_err());
    move |coordinator| {
        coordinator.report_listener_events(endpoint.take_diagnostics().events());
        coordinator.poll(&mut inbox)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn station_socket_accepts_only_the_provisioned_protected_directory() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let uid = rptadv_station_ipc::service_uid();
        assert_eq!(
            station_socket(None, uid).as_deref(),
            Some(Path::new("/run/rpt-advanced-control/api.sock"))
        );
        for invalid in [
            "",
            "relative",
            "/",
            "/./tmp",
            "/tmp/../run",
            "/tmp//run",
            "/tmp/",
        ] {
            assert_eq!(station_socket(Some(OsStr::new(invalid)), uid), None);
        }

        let root = std::env::temp_dir().join(format!("rpt-station-dir-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let directory = root.join("station");
        let alias = root.join("alias");
        assert_eq!(station_socket(Some(directory.as_os_str()), uid), None);
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o750)).unwrap();
        assert_eq!(
            station_socket(Some(directory.as_os_str()), uid),
            Some(directory.join("api.sock"))
        );
        assert_eq!(station_socket(Some(directory.as_os_str()), uid ^ 1), None);
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(station_socket(Some(directory.as_os_str()), uid), None);
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o750)).unwrap();
        std::fs::create_dir(directory.join("nested")).unwrap();
        symlink(&directory, &alias).unwrap();
        assert_eq!(station_socket(Some(alias.as_os_str()), uid), None);
        assert_eq!(
            station_socket(Some(alias.join("nested").as_os_str()), uid),
            None
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn service_provisioning_enforces_bootstrap_limits_before_startup() {
        use serde_json::{Value, json};

        let example = include_bytes!("../../../examples/rpt_advanced.service.json");
        let baseline: Value = serde_json::from_slice(example).unwrap();
        let decode = |value: &Value| Provisioning::decode(&serde_json::to_vec(value).unwrap());
        let mut padded = example.to_vec();
        padded.resize(LIMIT, b' ');
        assert!(Provisioning::decode(&padded).is_ok());
        padded.push(b' ');
        assert!(matches!(
            Provisioning::decode(&padded),
            Err(RuntimeError::Preparation)
        ));

        let authorities: Vec<_> = (0..33)
            .map(|index| format!("node-{index}.example:8443"))
            .collect();
        let mut configured = baseline.clone();
        configured["authorities"] = json!(&authorities[..32]);
        configured["webrtc_bind_address"] = json!("192.0.2.10");
        configured["webrtc_turn_credential"] = json!("turn-service");
        let defaults = decode(&baseline).unwrap();
        assert!(
            defaults
                .webrtc_setup(std::sync::Weak::new())
                .unwrap()
                .is_none()
        );
        let configured = decode(&configured).unwrap();
        let rtc = configured
            .webrtc_setup(std::sync::Weak::new())
            .unwrap()
            .unwrap();
        assert_eq!(rtc.bind, "192.0.2.10".parse::<IpAddr>().unwrap());
        assert_eq!(rtc.turn.as_deref(), Some("turn-service"));

        for (field, value) in [
            ("store_path", json!("relative/configuration")),
            ("store_path", json!("/var/lib/../configuration")),
            (
                "access",
                json!({"issuer":"https://accounts.example", "account_socket":"relative"}),
            ),
            ("listen", json!("192.0.2.10:8443")),
            ("webrtc_bind_address", json!("0.0.0.0")),
            ("webrtc_bind_address", json!("239.255.0.1")),
            ("webrtc_turn_credential", json!("turn-service")),
            ("authorities", json!([])),
            ("server_chain", json!([])),
            ("client_issuers", json!([])),
            ("clients", json!([])),
            ("authorities", json!(authorities)),
            ("unexpected", json!(true)),
        ] {
            let mut invalid = baseline.clone();
            invalid[field] = value;
            assert!(
                matches!(decode(&invalid), Err(RuntimeError::Preparation)),
                "bootstrap accepted invalid {field}"
            );
        }
    }

    #[test]
    fn speech_cache_is_a_sibling_inside_the_matching_service_state_directory() {
        let roots = OsStr::new("/var/lib/trial:/var/lib/packaged");
        for directory in ["/var/lib/trial", "/var/lib/packaged"] {
            let state = Path::new(directory);
            assert_eq!(
                speech_cache_directory(&state.join("configuration"), roots),
                Some(state.join("speech-cache"))
            );
        }
        for store in [
            "/var/lib/another/configuration",
            "/var/lib/trial",
            "/var/lib/trial/speech-cache",
        ] {
            assert_eq!(speech_cache_directory(Path::new(store), roots), None);
        }
        assert_eq!(
            speech_cache_directory(Path::new("/configuration"), OsStr::new("/")),
            None
        );
        assert_eq!(
            speech_cache_directory(Path::new("relative/configuration"), OsStr::new("relative")),
            None
        );
    }
}

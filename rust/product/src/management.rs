//! Authenticated HAL management of the durable desired state, outside the media plane.
pub(crate) mod access;
mod authoring;
mod commissioning;
mod devices;
pub(crate) mod factory_defaults;
pub(crate) mod graph;
pub(crate) mod live;
pub mod maintenance;
pub(crate) mod manual_links;
pub(crate) mod native;
mod operations;
mod recovery;
use recovery::Recovery;
mod openapi;
mod projections;
#[cfg(test)]
pub(crate) static FULL_PREPARATIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
mod recorded_announcements;
/// Accept a private recorded announcement on the serialized configuration writer.
pub(crate) type AnnouncementPublisher = Arc<
    dyn Fn(Id, Scope, Option<Id>, u32, Vec<u8>) -> Result<(), crate::voice_storage::Error>
        + Send
        + Sync,
>;

mod representation;
pub(crate) mod resources;
mod rig_control_options;
mod schema;
pub(crate) mod speech_voices;
pub(crate) mod stage;
pub(crate) mod status;
mod tuning;
mod voicemail;
pub(crate) mod webrtc_session;

use crate::{
    configuration_private::CredentialEdit,
    configuration_transaction::{
        Admission, Publication, Selected, StartupStatus, Transaction, TransactionError,
    },
};
use graph::{Graph, fresh};
pub use projections::PreparedConfiguration;
use representation::{Api, binding_id};
use rpt_advanced_core::{
    config::resources::{
        candidate::{
            ModularCandidate, ResourceId as Id, ResourceKind as Kind, ResourceRegistry,
            ResourceScope as Scope,
        },
        profiles::credentials::CredentialSlot,
        state::{Activation, ManifestRef},
    },
    management::routes::{Parameters, Route, Target},
};
use rptadv_peer_support::{
    https::{AdmittedRequest, CoordinatorInbox, HeaderMap, Method, Response, StatusCode},
    sealed_records::KeyId,
    working_files::{
        CaptureError, CaptureLimits, EditGuard, WorkingFiles, WriterLease,
        immutable::{InstallError, artifact_sha256},
    },
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    sync::{
        Arc, Mutex, RwLock,
        mpsc::{self, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

/// Value-free coordinator failure; caller-supplied JSON never enters errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// No current resource at this path.
    Missing,
    /// Malformed request or routing parameters.
    Malformed,
    /// Required strong resource precondition absent.
    PreconditionRequired,
    /// Validator does not match the selected representation.
    PreconditionFailed,
    /// Unsupported method for this profile.
    Method,
    /// Representation media type is unsuitable.
    Media,
    /// Client does not accept the response representation.
    Accept,
    /// An operation belongs to an earlier service boot.
    Gone,
    /// The authenticated caller lacks the source required for this effect.
    Forbidden,
    /// No current key authorizes this machine request.
    Unauthorized,
    /// Body exceeds staging limits.
    TooLarge,
    /// Invalid authoring projection.
    Invalid,
    /// Existing member, ownership, or pending transition conflicts.
    Conflict,
    /// A Linux username already exists.
    AccountExists,
    /// Deleting the account would leave the site without an account.
    LastAccount,
    /// The selected private key or runtime/domain owner is unavailable.
    Unavailable,
    /// Durable voicemail capacity has been reached.
    MailboxFull,
    /// The durable store could not be verified.
    Storage,
    /// The commit point's durability could not be verified.
    DurabilityUnknown,
}
impl Fault {
    fn wire(self) -> (StatusCode, &'static str) {
        use Fault::*;
        match self {
            Gone => (StatusCode::GONE, "expired_boot"),
            Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Missing => (StatusCode::NOT_FOUND, "not_found"),
            Malformed => (StatusCode::BAD_REQUEST, "malformed"),
            PreconditionRequired => (StatusCode::PRECONDITION_REQUIRED, "precondition_required"),
            PreconditionFailed => (StatusCode::PRECONDITION_FAILED, "precondition_failed"),
            Method => (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            Media => (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type"),
            Accept => (StatusCode::NOT_ACCEPTABLE, "not_acceptable"),
            TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
            Invalid => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_resource"),
            Conflict => (StatusCode::CONFLICT, "conflict"),
            AccountExists => (StatusCode::CONFLICT, "account_exists"),
            LastAccount => (StatusCode::CONFLICT, "last_account"),
            MailboxFull => (StatusCode::INSUFFICIENT_STORAGE, "mailbox_full"),
            Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            Storage => (StatusCode::SERVICE_UNAVAILABLE, "storage_fault"),
            DurabilityUnknown => (StatusCode::SERVICE_UNAVAILABLE, "durability_unknown"),
        }
    }
}
impl From<TransactionError> for Fault {
    fn from(e: TransactionError) -> Self {
        match e {
            TransactionError::Conflict | TransactionError::ExternalEdit => Self::Conflict,
            TransactionError::InvalidCandidate => Self::Invalid,
            TransactionError::SecretsUnavailable => Self::Unavailable,
            TransactionError::StorageFault => Self::Storage,
            TransactionError::DurabilityUnknown => Self::DurabilityUnknown,
        }
    }
}

impl From<InstallError> for Fault {
    fn from(error: InstallError) -> Self {
        match error {
            InstallError::Conflict => Self::Conflict,
            InstallError::Limits => Self::TooLarge,
            InstallError::DurabilityUnknown => Self::DurabilityUnknown,
            _ => Self::Storage,
        }
    }
}

/// Active state supplied exclusively by the running lifecycle owner.
#[derive(Clone, Default)]
pub struct Observed {
    pub(crate) domain: Arc<live::Domain>,
    pub(crate) status_edges: Option<Arc<status::edges::EdgeQueue>>,
    pub(crate) clock: Option<rpt_advanced_core::runtime::RuntimeClock>,
    pub(crate) status_ready: bool,
    /// Actually adopted revision, absent in management-only recovery.
    pub active_revision: Option<String>,
    /// Generation observed for each actual resource owner.
    pub owners: BTreeMap<Id, u64>,
}

/// Minimal state from one live observation, shared by the mTLS and local station probes.
pub(crate) fn probe_status(status_ready: bool, active_revision: Option<String>) -> Value {
    json!({
        "ready": status_ready && active_revision.is_some(),
        "active_revision": active_revision,
    })
}

/// Actual owner token and action policy from the existing lifecycle/dispatcher.
pub struct OperationOwner {
    /// Real active target, including its site or port authority.
    pub scope: Scope,
    /// Live generation work, retained by the normal command invocation.
    pub generation: Arc<rpt_advanced_core::runtime::GenerationWork>,
    /// Whether this owner requires an actual receiver/connection grant.
    pub requires_grant: bool,
}
/// Result at the existing domain dispatcher's admission boundary.
pub enum Effect {
    /// The domain accepted the operation.
    Admitted,
    /// A successful bounded typed radio query.
    Query(maintenance::QueryResult),
    /// No effect was admitted.
    Rejected,
    /// Effect status could not be established.
    Indeterminate,
}
impl Effect {
    fn label(&self) -> &'static str {
        match self {
            Self::Admitted | Self::Query(_) => "admitted",
            Self::Rejected => "rejected",
            Self::Indeterminate => "indeterminate",
        }
    }
}

/// Value-free events delivered to the existing control host for logging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Diagnostic {
    /// A public resource was normalized; values and untrusted field names are excluded.
    Resource(rpt_advanced_core::config::resources::candidate::CandidateWarning),
    /// A resolved command layer ignored an invalid or unsupported setting in this scope.
    Command(Scope, rpt_advanced_core::command_language::LanguageWarning),
    /// One coalesced transport availability event.
    Transport(rptadv_peer_support::https::TransportEvent),
    /// An envelope or private codec returned a recoverable warning.
    PrivateSettings(usize),
    /// An accepted configuration save remains in a pre-publication phase.
    SlowSave(&'static str),
    /// An unused managed recording could not be reconciled after adoption.
    RecordingCleanup,
    /// The coordinator fenced TX after losing a trustworthy owner or storage observation.
    Inhibited(Fault),
}

/// A terminal observation from the existing serialized hardware/runtime owner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdoptionOutcome {
    /// All affected owners confirmed the requested revision.
    Confirmed,
    /// The attempted transition failed and rollback was confirmed.
    RolledBack,
    /// An affected owner could not verify its state or rollback.
    RecoveryRequired,
}
impl AdoptionOutcome {
    fn state(self) -> Activation {
        match self {
            Self::Confirmed => Activation::Confirmed,
            Self::RolledBack => Activation::Failed,
            Self::RecoveryRequired => Activation::RecoveryRequired,
        }
    }
}

/// Runtime adoption may complete immediately or return one bounded outstanding confirmation.
pub struct Adoption(Confirmation);
enum Confirmation {
    Observed(AdoptionOutcome),
    Pending(mpsc::Receiver<AdoptionOutcome>),
}
impl Adoption {
    /// Record an actual terminal observation at the host boundary.
    pub fn observed(result: AdoptionOutcome) -> Self {
        Self(Confirmation::Observed(result))
    }
    /// Give the existing owner a single bounded channel for its later terminal confirmation.
    pub fn pending() -> (Self, SyncSender<AdoptionOutcome>) {
        let (send, recv) = mpsc::sync_channel(1);
        (Self(Confirmation::Pending(recv)), send)
    }

    #[cfg(test)]
    pub(crate) fn fixture_outcome(self) -> AdoptionOutcome {
        match self.0 {
            Confirmation::Observed(outcome) => outcome,
            Confirmation::Pending(completion) => completion
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("native adoption did not report its outcome"),
        }
    }
}

/// Runtime handoff. Preparation is effect-free, adoption returns the actual owner result.
/// Implementations must recheck the retained owner/generation before applying effects.
pub trait Runtime: Send + Sync + 'static {
    /// An owned prepared transition, independent of borrowed store/private buffers.
    type Prepared: Send;
    /// Reserve priority for interactive work while an optional idle media worker exists.
    fn user_activity(&self) -> Option<crate::media::ActivityGuard> {
        None
    }
    /// Whether this host implements acknowledged volatile station updates.
    fn supports_radio_preview(&self) -> bool {
        false
    }
    /// Whether the native host can reserve and verify a new radio interface.
    fn supports_commissioning(&self) -> bool {
        false
    }
    /// Read the verified hardware pair inventory without claiming a device.
    fn commissioning_inventory(&self) -> Result<Vec<crate::commissioning::Interface>, Fault> {
        Err(Fault::Unavailable)
    }
    /// Resolve a discovered or manual selector to a draft interface configuration.
    fn commissioning_bind(
        &self,
        _selection: &crate::commissioning::Selection,
    ) -> Result<crate::commissioning::PortHardware, Fault> {
        Err(Fault::Unavailable)
    }
    /// Reserve an unassigned interface using a normally resolved port profile.
    fn commissioning_open(
        &self,
        _id: Id,
        _hardware: &crate::commissioning::PortHardware,
        _settings: &crate::commissioning::Settings,
        _base_revision: &str,
        _profile: &rpt_advanced_core::config::resources::profiles::radio::RadioPortProfile,
    ) -> Result<crate::commissioning::Reading, Fault> {
        Err(Fault::Unavailable)
    }
    /// Observe the existing test owner without extending its lease or TX test.
    fn commissioning_snapshot(&self, _id: Id) -> Result<crate::commissioning::Reading, Fault> {
        Err(Fault::Unavailable)
    }
    /// List local serial ports that are unassigned and available to setup.
    fn commissioning_sa818_devices(&self) -> Vec<String> {
        Vec::new()
    }
    /// Read the complete active SA818 channel from the selected idle interface.
    fn commissioning_read_sa818(
        &self,
        _id: Id,
        _device: &str,
    ) -> Result<crate::commissioning_sa818::Channel, Fault> {
        Err(Fault::Unavailable)
    }
    /// Program a complete SA818 channel while the current setup interface is idle.
    fn commissioning_program_sa818(
        &self,
        _id: Id,
        _channel: &crate::commissioning_sa818::Channel,
    ) -> Result<crate::commissioning::Reading, Fault> {
        Err(Fault::Unavailable)
    }
    /// Retune the admitted radio during publication after the setup owner releases it.
    fn commissioning_retune_sa818(
        &self,
        channel: &crate::commissioning_sa818::Channel,
    ) -> Result<(), Fault> {
        crate::commissioning_sa818::retune(channel).map_err(|_| Fault::Conflict)
    }
    /// Execute one operation under the existing native test owner.
    fn commissioning_input(
        &self,
        _id: Id,
        _input: crate::commissioning::Input,
        _profile: Option<&rpt_advanced_core::config::resources::profiles::radio::RadioPortProfile>,
    ) -> Result<crate::commissioning::Reading, Fault> {
        Err(Fault::Unavailable)
    }
    /// Deassert PTT, release the interface and return durable settings for the port.
    fn commissioning_finish(&self, _id: Id) -> Result<crate::commissioning::PortHardware, Fault> {
        Err(Fault::Unavailable)
    }
    /// Stop and release a provisional interface, restoring temporary changes.
    fn commissioning_close(&self, _id: Id) -> Result<(), Fault> {
        Err(Fault::Unavailable)
    }
    /// Apply one same-radio update, or restore the accepted binding with no candidate.
    fn apply_radio_preview(
        &self,
        _port: Id,
        _expected_revision: &str,
        _owner_generation: u64,
        _configuration: Option<&PreparedConfiguration>,
    ) -> Result<(), Fault> {
        Err(Fault::Unavailable)
    }
    /// Whether the installed speech provider can check uploaded models.
    fn supports_speech_model_uploads(&self) -> bool {
        false
    }
    /// Verify a draft speech model through the current native adapter without keying.
    fn verify_speech_model(
        &self,
        _model: &std::path::Path,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<(), Fault> {
        Err(Fault::Unavailable)
    }
    /// Whether this process can authorize an ordinary save against this selected revision.
    /// Recovery operations retain their own explicit authorization and preconditions.
    fn permits_save(&self, revision: &str) -> bool;
    /// Restore outstanding native tuning before an explicitly authorized recovery.
    fn recover_radio_previews(&self) -> Result<(), Fault> {
        Ok(())
    }
    /// Dispatch one radio operation through the exact, still-live physical grant.
    fn maintenance(
        &self,
        _grant: Arc<maintenance::Grant>,
        _intent: rpt_advanced_core::command_language::Invocation,
    ) -> Effect {
        Effect::Rejected
    }
    /// Return after any outstanding manual overrides on this exact owner are cleared.
    fn clear_maintenance(&self, _grant: Arc<maintenance::Grant>) -> Result<(), Fault> {
        Ok(())
    }
    /// Validate all remaining domain relationships and prepare runtime adoption.
    fn prepare(
        &self,
        configuration: &PreparedConfiguration,
        revision: &str,
    ) -> Result<Self::Prepared, Fault>;
    /// Adopt a durable and published desired generation. A dropped or uncertain handoff requires recovery.
    fn adopt(&self, prepared: Self::Prepared) -> Adoption;
    /// Complete account preparation with the store's authenticated final ownership bindings.
    /// No provider or runtime effects are permitted before durable selection and publication.
    fn prepare_credentials(
        &self,
        prepared: &mut Self::Prepared,
        credentials: &crate::configuration_private::Credentials,
    ) -> Result<(), Fault>;
    /// Inhibit affected transmit owners when storage, private state, or activation durability is uncertain.
    /// This notification runs outside the media callback and carries no private material.
    fn inhibit_uncertain(&self, revision: Option<&str>, cause: Fault);
    /// Test observation after releasing the publishing guard and before runtime adoption.
    #[cfg(test)]
    fn after_publication(&self) {}
    /// Test fault at the operation ledger rename, before the root directory sync.
    #[cfg(test)]
    fn admission_rename_observed(&self) -> bool {
        true
    }
    /// Test observation after private preparation and immediately before final inspection.
    #[cfg(test)]
    fn before_final_inspection(&self) {}
    /// Test observation after a status request leaves the queue.
    #[cfg(test)]
    fn before_status_projection(&self, _: &std::sync::atomic::AtomicBool) {}
    /// Test observation after a restore is prepared and before its edit guard is reacquired.
    #[cfg(test)]
    fn before_recovery_recheck(&self) {}
    /// Test observation of the existing recovery desired-selector rename.
    #[cfg(test)]
    fn recovery_desired_rename_observed(&self) -> bool {
        true
    }
    /// Report a value-free diagnostic through the existing control-host logger.
    fn diagnostic(&self, event: Diagnostic);
    /// Read a bounded immutable owner snapshot without waiting for disk or adoption.
    fn observed(&self) -> Observed;
    /// Acquire real owner/generation against the expected active revision.
    fn operation_owner(
        &self,
        target: Id,
        expected_active: &str,
        action: &rpt_advanced_core::command_language::PreparedAction,
    ) -> Result<OperationOwner, Fault>;
    /// Dispatch through the normal domain handler with its actual source and ownership.
    fn dispatch(
        &self,
        expected_active: &str,
        invocation: rpt_advanced_core::command_language::Invocation,
    ) -> Effect;
}

/// Pristine catalog sources and capabilities supplied by the hardware inventory owner.
pub struct ProfileInputs {
    /// Installed source layers shared with this station's generation preparation.
    pub messages: rpt_advanced_core::messages::InstalledMessageSources,
    /// Cached public interface capabilities indexed by equipment kind, real port ID and property pointer.
    pub interfaces: BTreeMap<
        (Kind, Id, String),
        rpt_advanced_core::config::resources::profiles::equipment::InterfaceCapability,
    >,
}
impl ProfileInputs {
    pub(crate) fn installed() -> Arc<Self> {
        Arc::new(Self {
            messages: rpt_advanced_core::messages::InstalledMessageSources::capture(),
            interfaces: BTreeMap::new(),
        })
    }
}

// Immutable inputs belong to one Backend. A fresh coordinator starts with an empty cache.
struct PreparedViews {
    selection: ManifestRef,
    result: Result<PreparedConfiguration, Fault>,
    credential_slots: Vec<(Id, CredentialSlot)>,
}
struct Snapshot {
    registry: ResourceRegistry,
    revision: String,
    last_good: Option<String>,
    activation: &'static str,
    storage: &'static str,
    working: Option<String>,
    versions: BTreeMap<Id, String>,
    views: Arc<PreparedViews>,
    secrets_state: &'static str,
    configured: BTreeMap<Id, BTreeMap<&'static str, bool>>,
}
impl Snapshot {
    fn from_selected(s: &Selected, views: Arc<PreparedViews>) -> Self {
        let manifest = s.desired.manifest();
        let registry = manifest.registry();
        use crate::configuration_private::SecretsState;
        let secrets_state = match s.private.state() {
            SecretsState::Ready => "ready",
            SecretsState::Locked => "locked",
            SecretsState::Error => "error",
        };
        let mut configured = BTreeMap::<Id, BTreeMap<&'static str, bool>>::new();
        for &(id, slot) in &views.credential_slots {
            let flags = configured.entry(id).or_default();
            if let Some(value) = s.private.configured(id, slot) {
                let field = match slot {
                    CredentialSlot::AllStarLink
                    | CredentialSlot::Directory
                    | CredentialSlot::Proxy
                    | CredentialSlot::Phone => "password_configured",
                    CredentialSlot::Pin => "pin_configured",
                    CredentialSlot::Unlock => "unlock_configured",
                    CredentialSlot::Lock => "lock_configured",
                };
                flags.insert(field, value);
            }
        }
        Self {
            registry: registry.clone(),
            revision: manifest.revision().as_str().to_owned(),
            last_good: s
                .state
                .last_known_good
                .as_ref()
                .map(|r| r.revision.as_str().to_owned()),
            activation: match s.state.activation {
                Activation::Pending => "pending",
                Activation::Confirmed => "confirmed",
                Activation::Failed => "failed",
                Activation::RecoveryRequired => "recovery_required",
            },
            storage: if s.bookkeeping_fault {
                "storage_fault"
            } else {
                match s.status {
                    StartupStatus::Ready => "ready",
                    StartupStatus::Interrupted => "interrupted",
                    StartupStatus::ExternalEdit => "external_edit",
                    StartupStatus::StorageFault => "storage_fault",
                    StartupStatus::SecretsUnavailable => "secrets_unavailable",
                }
            },
            working: s.observed_working.map(|hash| hex(hash.as_bytes())),
            versions: registry
                .bindings()
                .filter_map(|b| {
                    Some((
                        b.id,
                        manifest.reference(b.id)?.version().as_str().to_owned(),
                    ))
                })
                .collect(),
            views,
            secrets_state,
            configured,
        }
    }
}

/// Outcome of a successful public inspection, including restrictions on a later handoff.
struct Inspection {
    projection_error: Option<Fault>,
    status: StartupStatus,
    bookkeeping_fault: bool,
}
/// A lease held during opening stays provisional until its first guarded admission check.
struct HeldWriter {
    lease: WriterLease,
    provisional: bool,
}

/// The protected store shared by the management worker and the native owner through drain.
pub struct ManagedStore {
    files: WorkingFiles,
    path: std::path::PathBuf,
    trusted: Id,
    limits: CaptureLimits,
    writer: RwLock<Option<HeldWriter>>,
}

impl ManagedStore {
    pub(crate) fn voice_root(&self) -> std::path::PathBuf {
        let mut path = self.path.as_os_str().to_owned();
        path.push(".voice-messaging");
        path.into()
    }

    /// Open the externally identified store. A blocked, ownerless startup releases its
    /// attempted lease so the offline maintenance owner can finish its operation.
    pub fn open(
        path: &std::path::Path,
        trusted: Id,
        limits: CaptureLimits,
    ) -> Result<Self, rpt_advanced_core::runtime::RuntimeError> {
        use rpt_advanced_core::runtime::RuntimeError;
        let files = WorkingFiles::open(path)
            .map_err(|_| RuntimeError::Preparation)?
            .with_identity(trusted.uuid());
        let lease = match files.try_writer_lease() {
            Ok(lease) => Some(lease),
            Err(CaptureError::Busy) => None,
            Err(_) => return Err(RuntimeError::Preparation),
        };
        let writer = match files.try_edit() {
            Ok(guard)
                if Transaction::new(&guard, limits)
                    .ordinary_writer_admission(trusted)
                    .is_ok() =>
            {
                let lease = lease.ok_or(RuntimeError::Busy)?;
                guard
                    .check_writer_lease(&lease)
                    .is_ok()
                    .then_some(HeldWriter {
                        lease,
                        provisional: false,
                    })
            }
            Err(CaptureError::Busy) => lease.map(|lease| HeldWriter {
                lease,
                provisional: true,
            }),
            _ => None,
        };
        Ok(Self {
            files,
            path: path.to_path_buf(),
            trusted,
            limits,
            writer: RwLock::new(writer),
        })
    }

    /// Verify the lifetime and maintenance record under the guard used for the effect.
    fn check_writer(
        &self,
        guard: &EditGuard<'_>,
        fresh: Option<&WriterLease>,
    ) -> Result<(), Fault> {
        let (proof, provisional) = {
            let writer = self.writer.read().expect("store writer lifetime");
            let held = writer.as_ref();
            let lease = held
                .map(|owner| &owner.lease)
                .or(fresh)
                .ok_or(Fault::Conflict)?;
            (
                guard.check_writer_lease(lease).map_err(lock_error),
                held.is_some_and(|owner| owner.provisional),
            )
        };
        let admission = proof.and_then(|()| {
            Transaction::new(guard, self.limits)
                .ordinary_writer_admission(self.trusted)
                .map_err(Fault::from)
        });
        if provisional {
            // The edit guard serializes admissions. A failed cold-start may have released
            // the lease while the receipt was being checked.
            let mut writer = self.writer.write().expect("store writer lifetime");
            let held = writer.as_mut().ok_or(Fault::Conflict)?;
            if admission.is_ok() {
                held.provisional = false;
            } else {
                *writer = None;
            }
        }
        admission
    }
}

/// The independent request coordinator can diagnose a stalled, serialized writer.
#[derive(Default)]
struct SaveProgress {
    phase: Mutex<Option<(&'static str, Instant)>>,
}

impl SaveProgress {
    fn track(&self) -> SaveAttempt<'_> {
        let attempt = SaveAttempt { progress: self };
        attempt.enter("validate candidate");
        attempt
    }

    fn overdue(&self, now: Instant) -> Option<&'static str> {
        let mut phase = self.phase.lock().expect("save progress");
        if phase.is_some_and(|(_, deadline)| now >= deadline) {
            return phase.take().map(|(name, _)| name);
        }
        None
    }
}

struct SaveAttempt<'a> {
    progress: &'a SaveProgress,
}
impl SaveAttempt<'_> {
    fn enter(&self, name: &'static str) {
        *self.progress.phase.lock().expect("save progress") =
            Some((name, Instant::now() + Duration::from_secs(1)));
    }
}

impl Drop for SaveAttempt<'_> {
    fn drop(&mut self) {
        self.progress.phase.lock().expect("save progress").take();
    }
}

struct Backend<R> {
    access: Option<Arc<access::Access>>,
    stopping: std::sync::atomic::AtomicBool,
    save_progress: SaveProgress,
    boot: Id,
    ledger: RwLock<Option<Arc<operations::Ledger>>>,
    maintenance: std::sync::Mutex<maintenance::Book>,
    tuning: Mutex<tuning::Book>,
    commissioning: Mutex<commissioning::Book>,
    store: Arc<ManagedStore>,
    key: KeyId,
    inputs: Arc<ProfileInputs>,
    runtime: Arc<R>,
    api: Arc<Api>,
    cached: Arc<RwLock<Option<Arc<Snapshot>>>>,
}

impl<R: Runtime> Backend<R> {
    fn admit_writer(
        &self,
        guard: &EditGuard<'_>,
        fresh: Option<&WriterLease>,
    ) -> Result<(), Fault> {
        self.store.check_writer(guard, fresh).inspect_err(|fault| {
            self.runtime.inhibit_uncertain(None, *fault);
        })
    }

    fn snapshot(
        &self,
        selected: &Selected,
        prepared: Option<PreparedConfiguration>,
    ) -> Result<Snapshot, Fault> {
        let prior = self
            .cached
            .read()
            .expect("management snapshot")
            .as_ref()
            .filter(|s| prepared.is_none() && s.views.selection == selected.state.desired)
            .map(|s| Arc::clone(&s.views));
        let views = match prior {
            Some(views) => views,
            None => {
                let candidate = selected
                    .desired
                    .assemble_candidate()
                    .map_err(|_| Fault::Storage)?;
                let credential_slots = candidate
                    .credential_owners()
                    .map_err(|_| Fault::Invalid)?
                    .into_keys()
                    .collect();
                let result = prepared.map_or_else(
                    || {
                        let zone = crate::schedule_zone::capture();
                        PreparedConfiguration::prepare(&candidate, zone.as_deref(), &self.inputs)
                    },
                    Ok,
                );
                Arc::new(PreparedViews {
                    selection: selected.state.desired.clone(),
                    result,
                    credential_slots,
                })
            }
        };
        Ok(Snapshot::from_selected(selected, views))
    }
    fn refresh(&self, startup: bool) -> Result<(), Fault> {
        let result = self.inspect_snapshot(startup);
        if let Err(error) = result
            && (startup || error != Fault::Conflict)
        {
            let previous = self.cached.write().expect("management snapshot").take();
            self.runtime
                .inhibit_uncertain(previous.as_ref().map(|s| s.revision.as_str()), error);
        }
        result
    }

    /// A clean historical selection is eligible for a real cold-start handoff.
    /// Unconfirmed, externally edited or interrupted stores stay management-only.
    fn cold_start(&self) -> Result<(), Fault> {
        let (revision, prepared) = {
            let guard = self
                .store
                .files
                .try_edit()
                .map_err(lock_error)
                .and_then(|guard| {
                    self.store.check_writer(&guard, None)?;
                    Ok(guard)
                })
                .inspect_err(|_| {
                    // No native handoff has started. Leave the directory free for maintenance.
                    self.store
                        .writer
                        .write()
                        .expect("store writer lifetime")
                        .take();
                })?;
            let tx = Transaction::new(&guard, self.store.limits).with_write_key(&self.key);
            let selected = tx.inspect()?;
            if selected.status != StartupStatus::Ready || selected.bookkeeping_fault {
                return Err(Fault::Unavailable);
            }
            let mut graph = Graph::selected(&selected.desired);
            if graph.migrate_radio_interface()? {
                let revision = fresh()?;
                let manifest = graph.manifest(revision)?;
                let zone = crate::schedule_zone::capture();
                let progress = self.save_progress.track();
                let prepared = self.publish_graph(
                    (&tx, &selected),
                    (&graph, &manifest),
                    &[],
                    &progress,
                    zone.as_deref(),
                    || Ok(()),
                )?;
                (revision.to_string(), prepared)
            } else {
                let snapshot = self.snapshot(&selected, None)?;
                let configuration = snapshot.views.result.as_ref().map_err(|error| *error)?;
                for warning in &configuration.public.warnings {
                    self.runtime.diagnostic(*warning);
                }
                let mut prepared = self.runtime.prepare(configuration, &snapshot.revision)?;
                self.runtime.prepare_credentials(
                    &mut prepared,
                    selected
                        .private
                        .credentials()
                        .map_err(|_| Fault::Unavailable)?,
                )?;
                self.admit_selected(
                    &tx,
                    &selected.state.desired,
                    false,
                    None,
                    Some(selected.digest),
                )?;
                (snapshot.revision, prepared)
            }
        };
        let outcome = self.adopt(&revision, prepared);
        self.finish_adoption(&revision, outcome)
    }

    fn inspect_snapshot(&self, startup: bool) -> Result<(), Fault> {
        let guard = self.store.files.try_edit().map_err(lock_error)?;
        let tx = Transaction::new(&guard, self.store.limits).with_write_key(&self.key);
        let mut selected = tx.inspect()?;
        if self.store.check_writer(&guard, None).is_err() {
            selected.status = StartupStatus::StorageFault;
        }
        self.publish_verified(&selected, startup, None).map(|_| ())
    }

    fn publish_verified(
        &self,
        selected: &Selected,
        startup: bool,
        prepared: Option<PreparedConfiguration>,
    ) -> Result<Inspection, Fault> {
        let view = self.snapshot(selected, prepared)?;
        let projection_error = view.views.result.as_ref().err().copied();
        // The failing bookkeeping write issued its inhibit at the point of failure.
        // Polling that same latch must not invalidate a later explicit repair.
        let blocked = if selected.status == StartupStatus::SecretsUnavailable {
            Some(Fault::Unavailable)
        } else if selected.status == StartupStatus::StorageFault
            || startup && selected.state.activation != Activation::Confirmed
        {
            Some(Fault::Storage)
        } else {
            projection_error
        };
        if let Some(fault) = blocked {
            self.runtime.inhibit_uncertain(Some(&view.revision), fault);
        }
        *self.cached.write().expect("management snapshot") = Some(Arc::new(view));
        Ok(Inspection {
            projection_error,
            status: selected.status,
            bookkeeping_fault: selected.bookkeeping_fault,
        })
    }

    /// Final private/store inspection at the adoption boundary. Readable public state
    /// remains available for locked or damaged selections, even when the handoff is denied.
    fn admit_selected(
        &self,
        tx: &Transaction<'_, '_>,
        expected: &ManifestRef,
        repairing_bookkeeping: bool,
        prepared: Option<PreparedConfiguration>,
        cold_selection: Option<rpt_advanced_core::config::resources::manifest::ContentHash>,
    ) -> Result<(), Fault> {
        #[cfg(test)]
        self.runtime.before_final_inspection();
        // The receipt binds the runtime plan to the full committed manifest, including its
        // private reference. Recheck current storage, key and working state under this guard.
        let inspection = tx
            .inspect()
            .map_err(Fault::from)
            .and_then(|selected| {
                if selected.state.desired != *expected
                    || cold_selection.is_some_and(|digest| digest != selected.digest)
                {
                    self.publish_verified(&selected, false, None)?;
                    return Err(Fault::DurabilityUnknown);
                }
                self.publish_verified(&selected, false, prepared)
            })
            .map_err(|fault| {
                self.runtime
                    .inhibit_uncertain(Some(expected.revision.as_str()), fault);
                Fault::Unavailable
            })?;
        match inspection.status {
            StartupStatus::SecretsUnavailable | StartupStatus::StorageFault => {
                Err(Fault::Unavailable)
            }
            StartupStatus::ExternalEdit => Err(Fault::Conflict),
            _ if inspection.bookkeeping_fault && !repairing_bookkeeping => Err(Fault::Unavailable),
            _ => inspection.projection_error.map_or(Ok(()), Err),
        }
    }

    fn mutate(
        &self,
        req: &AdmittedRequest,
        r: &Route,
        p: Parameters<'_>,
        relative: &str,
        progress: &SaveAttempt<'_>,
    ) -> Result<(StatusCode, Value, R::Prepared, String), Fault> {
        let kind = match r.target {
            Target::Collection(k)
            | Target::Member(k)
            | Target::Credentials(k)
            | Target::Section(k) => k,
            Target::Metadata => Kind::Metadata,
            _ => return Err(Fault::Method),
        };
        let guard = self.store.files.try_edit().map_err(lock_error)?;
        self.admit_writer(&guard, None)?;
        let transaction = Transaction::new(&guard, self.store.limits).with_write_key(&self.key);
        let selected = transaction.inspect()?;
        let snapshot = self.snapshot(&selected, None)?;
        let prior = self.api.read(
            r,
            p,
            relative,
            Some(&snapshot),
            &self.runtime.observed(),
            None,
        )?;
        let tag = validator(req.target.as_str(), &snapshot.revision, &prior);
        require(&req.headers, &tag)?;
        if selected.status == StartupStatus::SecretsUnavailable {
            return Err(Fault::Unavailable);
        }
        if selected.bookkeeping_fault || selected.status == StartupStatus::StorageFault {
            return Err(Fault::Storage);
        }
        if !self.runtime.permits_save(&snapshot.revision) {
            return Err(Fault::Conflict);
        }
        let scope = p
            .port
            .map_or(Scope::Site(snapshot.registry.site_id()), Scope::Port);
        let mut graph = Graph::selected(&selected.desired);
        let mut private = Vec::<CredentialEdit>::new();
        let mut written = None;
        let mut created = None;
        if req.method == Method::DELETE {
            let members = if matches!(r.target, Target::Collection(_)) {
                Vec::new()
            } else {
                let id = binding_id(&snapshot, r, p).ok_or(Fault::Missing)?;
                graph
                    .members(scope, kind)
                    .into_iter()
                    .filter(|m| *m != id)
                    .collect()
            };
            graph.set_members(scope, kind, &members)?;
        } else {
            let base = if kind == Kind::Event && !matches!(r.target, Target::Collection(_)) {
                let mut body = prior;
                let fields = body.as_object_mut().ok_or(Fault::Invalid)?;
                fields.remove("meta");
                fields.remove("_links");
                fields.remove("key");
                fields.remove("id");
                body
            } else {
                json!({"configuration":prior.get("configuration").cloned().unwrap_or(json!({}))})
            };
            let mut edit =
                authoring::stage(&req.method, r.target, kind, base, req.body.as_bytes())?;
            if req.method != Method::POST && matches!(r.target, Target::Collection(_)) {
                let ids = edit
                    .fields
                    .get("members")
                    .and_then(Value::as_array)
                    .ok_or(Fault::Invalid)?
                    .iter()
                    .map(|v| {
                        let text = v.as_str().ok_or(Fault::Invalid)?;
                        let id: Id = text.parse().map_err(|_| Fault::Invalid)?;
                        if id.to_string() != text {
                            return Err(Fault::Invalid);
                        }
                        Ok(id)
                    })
                    .collect::<Result<Vec<_>, Fault>>()?;
                graph.set_members(scope, kind, &ids)?;
            } else {
                let binding = if req.method == Method::POST {
                    let inherited_member = matches!(scope, Scope::Port(_))
                        && kind.is_named()
                        && edit.key.as_ref().is_some_and(|key| {
                            snapshot
                                .registry
                                .named_binding(Scope::Site(snapshot.registry.site_id()), kind, key)
                                .is_some()
                        });
                    let b = graph.create(scope, kind, edit.key)?;
                    if kind == Kind::Metadata {
                        let profile = edit.fields.remove("factory_profile").and_then(|value| {
                            factory_defaults::PortProfile::read(&value).or_else(|| {
                                self.runtime.diagnostic(Diagnostic::Resource(
                                    rpt_advanced_core::config::resources::candidate::CandidateWarning {
                                        resource: b,
                                        warning: rpt_advanced_core::config::resources::ResourceWarning::InvalidValue("factory_profile"),
                                    },
                                ));
                                None
                            })
                        });
                        let site = snapshot.views.result.as_ref().ok().and_then(|views| {
                            Some(
                                views
                                    .runtime()
                                    .scopes
                                    .get(&scope)?
                                    .metadata
                                    .callsign
                                    .as_str(),
                            )
                        });
                        let has_callsign =
                            factory_defaults::has_station_callsign(&edit.fields, site);
                        graph.seed_port(b.scope, profile.unwrap_or_default(), has_callsign)?;
                    } else if !inherited_member && matches!(kind, Kind::Identifier | Kind::Courtesy)
                    {
                        let catalog =
                            factory_defaults::Catalog::load().ok_or(Fault::Unavailable)?;
                        factory_defaults::new_member(&catalog, kind, &mut edit.fields);
                    }
                    created = Some(b.id);
                    b
                } else if let Some(id) = binding_id(&snapshot, r, p) {
                    snapshot.registry.by_id(id).ok_or(Fault::Missing)?
                } else {
                    graph.ensure_section(scope, kind)?
                };
                if !matches!(r.target, Target::Credentials(_)) {
                    graph.replace(binding, edit.fields)?;
                    written = Some(binding);
                }
                private = edit
                    .private
                    .into_iter()
                    .map(|(slot, change)| CredentialEdit {
                        resource: binding.id,
                        slot,
                        change,
                    })
                    .collect();
            }
        }
        graph.preserve_legacy_multiport(&selected.desired)?;
        let revision = fresh()?;
        let zone = crate::schedule_zone::capture();
        let mut manifest = graph.manifest(revision)?;
        if let Some(binding) = written {
            let candidate = graph.assemble(&manifest)?;
            let projections =
                PreparedConfiguration::prepare(&candidate, zone.as_deref(), &self.inputs)?;
            for warning in &projections.public.warnings {
                self.runtime.diagnostic(*warning);
            }
            graph.replace(binding, projections.public.normalized(binding)?)?;
            manifest = graph.manifest(revision)?;
        }
        let prepared = self.publish_graph(
            (&transaction, &selected),
            (&graph, &manifest),
            &private,
            progress,
            zone.as_deref(),
            || Ok(()),
        )?;
        drop(guard);
        #[cfg(test)]
        self.runtime.after_publication();
        let result = if let Some(id) = created {
            json!({"created":id.to_string()})
        } else {
            json!({})
        };
        Ok((
            if created.is_some() {
                StatusCode::CREATED
            } else {
                StatusCode::ACCEPTED
            },
            result,
            prepared,
            revision.to_string(),
        ))
    }

    fn publish_graph(
        &self,
        selection: (&Transaction<'_, '_>, &Selected),
        graph: (
            &Graph<'_>,
            &rpt_advanced_core::config::resources::manifest::PublicManifest,
        ),
        private: &[CredentialEdit],
        progress: &SaveAttempt<'_>,
        zone: Option<&str>,
        effect: impl FnOnce() -> Result<(), TransactionError>,
    ) -> Result<R::Prepared, Fault> {
        let (transaction, selected) = selection;
        let (graph, manifest) = graph;
        let candidate = graph.assemble(manifest)?;
        validate_port_transition(selected, &candidate)?;
        let compiled = PreparedConfiguration::prepare(&candidate, zone, &self.inputs)?;
        self.clear_radio_previews(false)?;
        progress.enter("prepare station and site owners");
        let mut prepared = self
            .runtime
            .prepare(&compiled, manifest.revision().as_str())?;
        progress.enter("inventory working files");
        let source = transaction.inventory()?;
        progress.enter("stage durable selection");
        let (receipt, store_warnings) = transaction.commit_prepared(
            Publication {
                admission: Admission::Save {
                    state: selected.digest,
                },
                source: &source,
                manifest,
                objects: &graph.changed(),
                journal_id: fresh()?,
                edits: private,
            },
            |credentials| {
                progress.enter("prepare credential owners");
                let result = self
                    .runtime
                    .prepare_credentials(&mut prepared, credentials)
                    .map_err(|_| TransactionError::Conflict);
                progress.enter("commit durable selection");
                result.and_then(|()| effect())
            },
        )?;
        if store_warnings > 0 {
            self.runtime
                .diagnostic(Diagnostic::PrivateSettings(store_warnings));
        }
        progress.enter("publish selected revision");
        self.complete_publication(transaction, &receipt.desired, compiled)?;
        Ok(prepared)
    }

    fn complete_publication(
        &self,
        tx: &Transaction<'_, '_>,
        expected: &ManifestRef,
        prepared: PreparedConfiguration,
    ) -> Result<(), Fault> {
        let revision = expected.revision.as_str();
        // The selector is already durable. A failed publication can no longer be
        // reported as an ordinary pre-commit conflict or a rejected recovery.
        tx.reconcile().map_err(|_| {
            self.runtime
                .inhibit_uncertain(Some(revision), Fault::DurabilityUnknown);
            Fault::DurabilityUnknown
        })?;
        self.admit_selected(tx, expected, false, Some(prepared), None)
            .map_err(|fault| {
                if fault == Fault::Conflict {
                    self.runtime
                        .inhibit_uncertain(Some(revision), Fault::DurabilityUnknown);
                }
                Fault::DurabilityUnknown
            })
    }

    fn adopt(&self, revision: &str, prepared: R::Prepared) -> Activation {
        let result = match self.runtime.adopt(prepared).0 {
            Confirmation::Observed(result) => result,
            Confirmation::Pending(completion) => loop {
                match completion.recv_timeout(std::time::Duration::from_millis(100)) {
                    Ok(result) => break result,
                    Err(mpsc::RecvTimeoutError::Timeout)
                        if !self.stopping.load(std::sync::atomic::Ordering::Acquire) => {}
                    Err(_) => break AdoptionOutcome::RecoveryRequired,
                }
            },
        };
        match result {
            // A confirmed rollback has already stopped the failed candidate and
            // restored every touched incumbent. Preserve unrelated running stations.
            AdoptionOutcome::Confirmed | AdoptionOutcome::RolledBack => {}
            AdoptionOutcome::RecoveryRequired => self
                .runtime
                .inhibit_uncertain(Some(revision), Fault::DurabilityUnknown),
        }
        result.state()
    }
    fn finish_adoption(&self, revision: &str, observed: Activation) -> Result<(), Fault> {
        let result = (|| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let guard = loop {
                match self.store.files.try_edit() {
                    Err(CaptureError::Busy)
                        if std::time::Instant::now() < until
                            && !self.stopping.load(std::sync::atomic::Ordering::Acquire) =>
                    {
                        thread::sleep(std::time::Duration::from_millis(10))
                    }
                    result => break result.map_err(lock_error)?,
                }
            };
            self.admit_writer(&guard, None)?;
            let tx = Transaction::new(&guard, self.store.limits).with_write_key(&self.key);
            let selected = tx.inspect()?;
            if selected.state.desired.revision.as_str() != revision {
                return Err(Fault::DurabilityUnknown);
            }
            tx.record_activation(&selected, observed)
                .map_err(|_| Fault::DurabilityUnknown)?;
            // A successful receipt clears the bookkeeping fault under this edit guard.
            let selected = tx.inspect().map_err(|_| Fault::DurabilityUnknown)?;
            let inspection = self
                .publish_verified(&selected, false, None)
                .map_err(|_| Fault::DurabilityUnknown)?;
            if observed == Activation::Confirmed
                && inspection.status == StartupStatus::Ready
                && inspection.projection_error.is_none()
                && recorded_announcements::reclaim(
                    &self.store.voice_root(),
                    &guard,
                    self.store.limits,
                    &selected,
                )
                .is_err()
            {
                self.runtime.diagnostic(Diagnostic::RecordingCleanup);
            }
            Ok(())
        })();
        if result.is_err() {
            self.store.files.mark_bookkeeping_fault();
            self.runtime
                .inhibit_uncertain(Some(revision), Fault::DurabilityUnknown);
        }
        result
    }

    fn process(&self, req: AdmittedRequest) {
        let _foreground = self.runtime.user_activity();
        let path = req.target.path();
        // The dispatcher and worker share the same immutable route inventory.
        let (r, p) = self.api.lookup(path).expect("routed management write");
        let relative = &path[self.api.mount.len()..];
        if let Some((access, principal)) = self.access.as_ref().zip(req.browser_principal())
            && let Err(fault) = access
                .browser_authority(principal)
                .and_then(|authority| access::route_authority(&authority, r.target, p, &req.method))
        {
            let reply = error_response(&self.api, relative, &r.profile, fault, Some(r));
            req.respond(reply);
            return;
        }
        if r.target.is_access() {
            let reply = self
                .access
                .as_ref()
                .ok_or(Fault::Unavailable)
                .and_then(|access| access.request(&self.api, self, &req, r, p))
                .unwrap_or_else(|fault| {
                    error_response(&self.api, relative, &r.profile, fault, Some(r))
                });
            req.respond(reply);
            return;
        }
        if matches!(r.target, Target::SpeechVoices | Target::SpeechVoice) {
            let reply = self
                .speech_voice_request(&req, r, p)
                .unwrap_or_else(|fault| {
                    error_response(&self.api, relative, &r.profile, fault, Some(r))
                });
            req.respond(reply);
            return;
        }
        if r.target == Target::Operation {
            let result = self.operation(&req, p);
            let reply = match result {
                Ok((status, body)) => response(status, body, Some(r), "application/hal+json"),
                Err(e) => error_response(&self.api, relative, &r.profile, e, Some(r)),
            };
            req.respond(reply);
            return;
        }
        if r.target.is_radio_preview() {
            let reply = self.radio_preview(&req, r, p).unwrap_or_else(|fault| {
                error_response(&self.api, relative, &r.profile, fault, Some(r))
            });
            req.respond(reply);
            return;
        }
        if r.target.is_commissioning() {
            let session = p.session;
            self.process_commissioning(req, r, session);
            return;
        }
        let progress = self.save_progress.track();
        let result = self.mutate(&req, r, p, relative, &progress);
        match result {
            Err(e) => {
                progress.enter("refresh status after rejected save");
                let _ = self.refresh(false);
                if matches!(e, Fault::Storage | Fault::DurabilityUnknown) {
                    self.runtime.inhibit_uncertain(None, e);
                }
                let response = error_response(&self.api, relative, &r.profile, e, Some(r));
                req.respond(response);
            }
            Ok((status, mut body, prepared, revision)) => {
                progress.enter("build save receipt");
                body["desired_revision"] = json!(revision);
                let created = body.get("created").and_then(Value::as_str);
                let location = created.map(|id| format!("{}{relative}{id}/", self.api.mount));
                let surviving = if let Some(path) = &location {
                    &path[self.api.mount.len()..]
                } else if req.method == Method::DELETE
                    && matches!(r.target, Target::Member(_) | Target::Metadata)
                {
                    &relative[..relative
                        .trim_end_matches('/')
                        .rfind('/')
                        .expect("member parent")
                        + 1]
                } else {
                    relative
                };
                let path = format!("{}{surviving}", self.api.mount);
                let (subject, params) = self.api.lookup(&path).expect("receipt route");
                let mut links = self.api.links(surviving, &subject.profile);
                links["up"] = self.api.parent_link(subject, params);
                links["rpt:changes"] = json!({"href":format!("{}/changes/",self.api.mount)});
                body["_links"] = links;
                let mut reply = response(status, body, Some(r), "application/hal+json");
                if let Some(location) = location {
                    reply
                        .headers_mut()
                        .insert("location", location.parse().expect("canonical location"));
                }
                drop(progress);
                req.respond(reply);
                let outcome = self.adopt(&revision, prepared);
                let _ = self.finish_adoption(&revision, outcome);
            }
        }
    }
}

fn validate_port_transition(
    selected: &Selected,
    candidate: &ModularCandidate<'_>,
) -> Result<(), Fault> {
    if selected
        .desired
        .manifest()
        .registry()
        .port_keys()
        .eq(candidate.registry().port_keys())
    {
        return Ok(());
    }
    let previous = selected
        .desired
        .assemble_candidate()
        .map_err(|_| Fault::Storage)?;
    candidate
        .validate_port_transition_from(&previous)
        .map_err(|_| Fault::Conflict)
}

fn lock_error(error: CaptureError) -> Fault {
    if error == CaptureError::Busy {
        Fault::Conflict
    } else {
        Fault::Storage
    }
}

enum WriteRequest {
    Http(Box<AdmittedRequest>),
    HostReload(SyncSender<Result<(), Fault>>),
    Station(
        operations::StationRequest,
        tokio::sync::oneshot::Sender<Result<Value, Fault>>,
    ),
    RecordedAnnouncement(recorded_announcements::Edit, SyncSender<Result<Id, Fault>>),
}

/// Weak sender held by the native service frontend. The store worker drains on
/// coordinator drop even if a frontend still owns its last receipt.
#[derive(Clone)]
pub(crate) struct StationWriter {
    writer: std::sync::Weak<SyncSender<WriteRequest>>,
    busy: Arc<std::sync::atomic::AtomicBool>,
}

impl StationWriter {
    #[cfg(test)]
    pub(crate) fn disconnected() -> Self {
        Self {
            writer: Default::default(),
            busy: Default::default(),
        }
    }

    /// Share the existing single admission slot with HTTP edits and lifecycle reload.
    fn submit(&self, request: WriteRequest) -> Result<(), Fault> {
        let writer = self.writer.upgrade().ok_or(Fault::Unavailable)?;
        self.busy
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map_err(|_| Fault::Conflict)?;
        if writer.try_send(request).is_err() {
            self.busy.store(false, std::sync::atomic::Ordering::Release);
            return Err(Fault::Unavailable);
        }
        Ok(())
    }
}

/// One lifecycle reload receipt remains attached to the originating host.
pub(crate) struct HostReload {
    writer: StationWriter,
    receipt: Option<mpsc::Receiver<Result<(), Fault>>>,
}

impl HostReload {
    pub(crate) fn begin(&mut self) -> Result<(), Fault> {
        if self.receipt.is_some() {
            return Err(Fault::Conflict);
        }
        let (send, receive) = mpsc::sync_channel(1);
        self.writer.submit(WriteRequest::HostReload(send))?;
        self.receipt = Some(receive);
        Ok(())
    }

    pub(crate) fn poll(&mut self) -> Result<bool, Fault> {
        let Some(receipt) = self.receipt.as_ref() else {
            return Ok(true);
        };
        let result = match receipt.try_recv() {
            Ok(outcome) => outcome,
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => Err(Fault::DurabilityUnknown),
        };
        self.receipt = None;
        result.map(|()| true)
    }
}

/// Status pages may scan and serialize a full capture. Keep that work off the
/// request admission and status publication loop.
struct StatusProjection {
    send: Option<SyncSender<AdmittedRequest>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl StatusProjection {
    fn start<R: Runtime>(
        status: Arc<status::StatusApi>,
        backend: Arc<Backend<R>>,
    ) -> Result<Self, Fault> {
        let (send, recv) = mpsc::sync_channel::<AdmittedRequest>(2);
        let worker = thread::Builder::new()
            .name("rpt-status-read".into())
            .spawn(move || {
                while let Ok(req) = recv.recv() {
                    #[cfg(test)]
                    backend.runtime.before_status_projection(&backend.stopping);
                    if backend.stopping.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    if !req.connection.is_alive() {
                        continue;
                    }
                    let api = &backend.api;
                    let rel = &req.target.path()[api.mount.len()..];
                    // Coordinator::serve queues only GETs for literal status routes.
                    let route = &api.routes[rel];
                    let output = status.handle(&req, route, api, backend.boot);
                    if backend.stopping.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    if !req.connection.is_alive() {
                        continue;
                    }
                    match output {
                        Ok(status::Output::Http(reply)) => req.respond(reply),
                        Ok(status::Output::Stream(stream)) => req.respond_status_stream(stream),
                        Err(fault) => {
                            let reply =
                                error_response(api, rel, &route.profile, fault, Some(route));
                            req.respond(reply);
                        }
                    }
                }
            })
            .map_err(|_| Fault::Unavailable)?;
        Ok(Self {
            send: Some(send),
            worker: Some(worker),
        })
    }

    fn stop(&mut self) {
        self.send.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for StatusProjection {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Bounded authenticated request consumer. Call from a management thread.
pub struct Coordinator<R> {
    access: Option<Arc<access::Access>>,
    voicemail: Option<voicemail::Requests>,
    status: Arc<status::StatusApi>,
    status_projection: StatusProjection,
    voice_requests: speech_voices::VoiceRequests,
    webrtc: Option<Mutex<webrtc_session::Signaling>>,
    backend: Arc<Backend<R>>,
    boot: Id,
    busy: Arc<std::sync::atomic::AtomicBool>,
    api: Arc<Api>,
    runtime: Arc<R>,
    cached: Arc<RwLock<Option<Arc<Snapshot>>>>,
    send: Option<Arc<SyncSender<WriteRequest>>>,
    worker: Option<thread::JoinHandle<()>>,
}
#[derive(Default)]
struct ServiceOwners {
    webrtc: Option<Box<dyn webrtc_session::Transport>>,
    access: Option<Arc<access::Access>>,
    voicemail: Option<Arc<crate::voice_storage::VoiceStore>>,
}

impl<R: Runtime> Coordinator<R> {
    /// Open a public management snapshot on the control plane and start one serialized write worker.
    pub fn new(
        store: Arc<ManagedStore>,
        key: KeyId,
        mount: &str,
        runtime: Arc<R>,
    ) -> Result<Self, Fault> {
        Self::with_profile_inputs(store, key, mount, runtime, ProfileInputs::installed())
    }
    /// Start the coordinator with the same immutable preparation inputs supplied to the runtime host.
    pub fn with_profile_inputs(
        store: Arc<ManagedStore>,
        key: KeyId,
        mount: &str,
        runtime: Arc<R>,
        inputs: Arc<ProfileInputs>,
    ) -> Result<Self, Fault> {
        Self::start(
            store,
            key,
            mount,
            runtime,
            inputs,
            false,
            ServiceOwners::default(),
        )
    }

    pub(crate) fn for_service(
        store: Arc<ManagedStore>,
        key: KeyId,
        runtime: Arc<R>,
        inputs: Arc<ProfileInputs>,
    ) -> Result<Self, Fault> {
        Self::for_service_with_webrtc(store, key, runtime, inputs, None)
    }

    /// Enable the signaling inventory only with a real service transport owner.
    pub(crate) fn for_service_with_webrtc(
        store: Arc<ManagedStore>,
        key: KeyId,
        runtime: Arc<R>,
        inputs: Arc<ProfileInputs>,
        owner: Option<Box<dyn webrtc_session::Transport>>,
    ) -> Result<Self, Fault> {
        Self::for_service_with_access(store, key, runtime, inputs, owner, None, None)
    }

    pub(crate) fn for_service_with_access(
        store: Arc<ManagedStore>,
        key: KeyId,
        runtime: Arc<R>,
        inputs: Arc<ProfileInputs>,
        owner: Option<Box<dyn webrtc_session::Transport>>,
        access: Option<Arc<access::Access>>,
        voicemail: Option<Arc<crate::voice_storage::VoiceStore>>,
    ) -> Result<Self, Fault> {
        Self::start(
            store,
            key,
            "/api/v1",
            runtime,
            inputs,
            true,
            ServiceOwners {
                webrtc: owner,
                access,
                voicemail,
            },
        )
    }

    fn start(
        store: Arc<ManagedStore>,
        key: KeyId,
        mount: &str,
        runtime: Arc<R>,
        inputs: Arc<ProfileInputs>,
        cold_start: bool,
        ServiceOwners {
            webrtc: owner,
            access,
            voicemail,
        }: ServiceOwners,
    ) -> Result<Self, Fault> {
        let accounts_available = access.is_some();
        let api = Arc::new(
            Api::with_service_owners(
                mount,
                owner.is_some(),
                runtime.supports_radio_preview(),
                accounts_available,
                accounts_available && voicemail.is_some(),
            )?
            .with_commissioning(accounts_available && runtime.supports_commissioning())?,
        );
        let cached = Arc::new(RwLock::new(None));
        let boot = fresh()?;
        let webrtc = owner.map(|transport| {
            Mutex::new(
                webrtc_session::Signaling::new(boot, transport).with_accounts(access.clone()),
            )
        });
        let initial = store
            .files
            .try_edit()
            .ok()
            .and_then(|g| operations::Ledger::read(&g, boot).ok())
            .map(Arc::new);
        let backend = Arc::new(Backend {
            access: access.clone(),
            stopping: std::sync::atomic::AtomicBool::new(false),
            save_progress: SaveProgress::default(),
            boot,
            ledger: RwLock::new(initial),
            maintenance: Default::default(),
            tuning: Default::default(),
            commissioning: Default::default(),
            store,
            key,
            inputs,
            api: Arc::clone(&api),
            runtime: Arc::clone(&runtime),
            cached: Arc::clone(&cached),
        });
        if backend.refresh(true).is_err() && !cold_start {
            // This constructor has no first cold-start attempt left to resolve the lease.
            backend
                .store
                .writer
                .write()
                .expect("store writer lifetime")
                .take_if(|held| held.provisional);
        }
        let voice_requests = speech_voices::VoiceRequests::start(Arc::clone(&backend))?;
        let status = Arc::new(status::StatusApi::new());
        let status_projection = StatusProjection::start(Arc::clone(&status), Arc::clone(&backend))?;
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(cold_start));
        let pending = busy.clone();
        let (send, recv) = mpsc::sync_channel(1);
        let writer = Arc::clone(&backend);
        let worker = thread::Builder::new()
            .name("rpt-management-store".into())
            .spawn(move || {
                if cold_start {
                    if let Err(fault) = writer.cold_start() {
                        writer.runtime.inhibit_uncertain(None, fault);
                    }
                    pending.store(false, std::sync::atomic::Ordering::Release);
                }
                loop {
                    match recv.recv_timeout(Duration::from_secs(1)) {
                        Ok(WriteRequest::Http(req)) => {
                            let _ = writer.clear_radio_previews(true);
                            writer.expire_commissioning(false);
                            writer.process(*req);
                        }
                        Ok(WriteRequest::HostReload(reply)) => {
                            let _foreground = writer.runtime.user_activity();
                            let _ = reply.send(writer.service_reload());
                        }
                        Ok(WriteRequest::Station(request, reply)) => {
                            // The durable writer completes an admitted operation even if its
                            // connection has gone away. Release admission before waking the reader.
                            let outcome = writer.station_request(request);
                            pending.store(false, std::sync::atomic::Ordering::Release);
                            let _ = reply.send(outcome);
                            continue;
                        }
                        Ok(WriteRequest::RecordedAnnouncement(edit, reply)) => {
                            let _foreground = writer.runtime.user_activity();
                            let _ = reply.send(writer.record_announcement(edit));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let _ = writer.clear_radio_previews(true);
                            writer.expire_commissioning(false);
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    pending.store(false, std::sync::atomic::Ordering::Release);
                }
                let _ = writer.clear_radio_previews(false);
                writer.expire_commissioning(true);
            })
            .map_err(|_| Fault::Unavailable)?;
        let send = Arc::new(send);
        let announcements = recorded_announcements::Publisher {
            writer: Arc::downgrade(&send),
            busy: Arc::clone(&busy),
        };
        let voicemail = access
            .as_ref()
            .zip(voicemail)
            .map(|(access, store)| {
                voicemail::Requests::start(
                    Arc::clone(&backend),
                    Arc::clone(access),
                    store,
                    announcements,
                )
            })
            .transpose()?;
        Ok(Self {
            access,
            voicemail,
            status,
            status_projection,
            voice_requests,
            webrtc,
            backend,
            boot,
            busy,
            api,
            runtime,
            cached,
            send: Some(send),
            worker: Some(worker),
        })
    }

    pub(crate) fn announcement_publisher(&self) -> AnnouncementPublisher {
        let publisher = recorded_announcements::Publisher {
            writer: Arc::downgrade(self.send.as_ref().expect("running writer")),
            busy: Arc::clone(&self.busy),
        };
        Arc::new(move |owner, scope, member, minutes, data| {
            publisher
                .submit(recorded_announcements::Edit {
                    owner,
                    scope,
                    member,
                    minutes,
                    data,
                })
                .map(|_| ())
                .map_err(|fault| match fault {
                    Fault::Invalid => crate::voice_storage::Error::Invalid,
                    Fault::Missing => crate::voice_storage::Error::NotFound,
                    Fault::Storage | Fault::DurabilityUnknown => {
                        crate::voice_storage::Error::Storage
                    }
                    _ => crate::voice_storage::Error::Unavailable,
                })
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture_record_announcement_with_existing_id(
        &self,
        owner: Id,
        port: Id,
        data: Vec<u8>,
    ) -> Result<Id, Fault> {
        graph::with_next_test_id(port, || {
            self.backend
                .record_announcement(recorded_announcements::Edit {
                    owner,
                    scope: Scope::Port(port),
                    member: None,
                    minutes: 7,
                    data,
                })
        })
    }

    pub(crate) fn station_writer(&self) -> StationWriter {
        StationWriter {
            writer: Arc::downgrade(self.send.as_ref().expect("running coordinator")),
            busy: Arc::clone(&self.busy),
        }
    }

    pub(crate) fn host_reload(&self) -> HostReload {
        HostReload {
            writer: self.station_writer(),
            receipt: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture_reject_store_writes(
        &mut self,
        disconnected: bool,
        verify: impl FnOnce(&Self, &std::sync::atomic::AtomicBool),
    ) {
        let (send, receive) = mpsc::sync_channel(1);
        let receiver = (!disconnected).then_some(receive);
        if receiver.is_some() {
            let (receipt, _) = mpsc::sync_channel(1);
            assert!(send.try_send(WriteRequest::HostReload(receipt)).is_ok());
        }
        self.send = Some(Arc::new(send));
        verify(self, &self.busy);
        if let Some(receiver) = receiver {
            assert!(matches!(
                receiver.try_recv(),
                Ok(WriteRequest::HostReload(_))
            ));
        }
    }

    /// Deliver one registered read to an unrelated owner without changing its admission.
    #[cfg(test)]
    pub(crate) fn fixture_deliver_to_wrong_worker(&self, request: AdmittedRequest) {
        assert_eq!(request.method, Method::GET);
        let path = request.target.path();
        let (route, params) = self.api.lookup(path).expect("registered fixture route");
        if route.target == Target::WebRtcSession {
            assert!(
                self.voicemail
                    .as_ref()
                    .expect("fixture voicemail worker")
                    .submit(request)
                    .is_ok()
            );
            return;
        }
        assert_eq!(route.target, Target::Desired);
        let principal = request.browser_principal().expect("admitted fixture user");
        let authority = self
            .access
            .as_ref()
            .expect("fixture account broker")
            .browser_authority(principal)
            .unwrap();
        access::route_authority(&authority, route.target, params, &request.method).unwrap();
        let progress = self.backend.save_progress.track();
        let relative = &path[self.api.mount.len()..];
        let fault = self
            .backend
            .mutate(&request, route, params, relative, &progress)
            .err()
            .expect("misrouted read must be rejected by the graph writer");
        let reply = error_response(&self.api, relative, &route.profile, fault, Some(route));
        request.respond(reply);
    }

    /// Drain coalesced listener health events and then claim at most one request.
    pub fn poll_listener(
        &self,
        listener: &rptadv_peer_support::https::Listener,
        inbox: &mut CoordinatorInbox,
    ) -> bool {
        self.report_listener_events(listener.take_diagnostics().events());
        self.poll(inbox)
    }

    fn report_listener_events(
        &self,
        events: impl IntoIterator<Item = rptadv_peer_support::https::TransportEvent>,
    ) {
        for event in events {
            self.runtime.diagnostic(Diagnostic::Transport(event));
        }
    }

    /// Claim at most one authenticated request. GET uses only the published read snapshot.
    pub fn poll(&self, inbox: &mut CoordinatorInbox) -> bool {
        if self.busy.load(std::sync::atomic::Ordering::Acquire)
            && let Some(phase) = self.backend.save_progress.overdue(Instant::now())
        {
            self.runtime.diagnostic(Diagnostic::SlowSave(phase));
        }
        self.status.tick(|| {
            let saved = self.cached.read().expect("management snapshot").clone()?;
            Some((self.runtime.observed(), saved))
        });
        let signaled = self.webrtc.as_ref().is_some_and(|owner| {
            owner
                .lock()
                .expect("WebRTC signaling owner")
                .poll(&self.runtime.observed(), Instant::now())
        });
        let Some(req) = inbox.try_recv() else {
            return signaled;
        };
        self.serve(req);
        true
    }

    fn serve(&self, mut req: AdmittedRequest) {
        let path = req.target.path();
        let (route, params) = match self.api.lookup(path) {
            Ok(v) => v,
            Err(e) => {
                req.respond(error_response(&self.api, "/", "api", e, None));
                return;
            }
        };
        let rel = &path[self.api.mount.len()..];
        let media = openapi::media(route);
        let send_error = |fault| error_response(&self.api, rel, &route.profile, fault, Some(route));
        // Check the pinned TLS identity before any delegated actor can replace it.
        // A worker polling for activation must neither refresh storage nor count
        // as an interactive user of the station.
        if req.actor.as_str() == "appliance-management-probe" {
            let reply = if req.method != Method::GET || route.target != Target::Health {
                send_error(Fault::Forbidden)
            } else if req.target.query().is_some() {
                send_error(Fault::Malformed)
            } else if !accepts(&req.headers, media) {
                send_error(Fault::Accept)
            } else {
                let live = self.runtime.observed();
                let body = json!({
                    "_links": self.api.links(rel, &route.profile),
                    "status": probe_status(live.status_ready, live.active_revision),
                });
                validated_response(req.target.as_str(), "", body, route, media)
            };
            req.respond(reply);
            return;
        }
        let worker_unavailable = |request: AdmittedRequest| {
            let relative = &request.target.path()[self.api.mount.len()..];
            let reply = error_response(
                &self.api,
                relative,
                &route.profile,
                Fault::Unavailable,
                Some(route),
            );
            request.respond(reply);
        };
        let machine = req.api_credential().is_some();
        let status_upgrade = req.is_status_upgrade();
        let mut browser_permissions = None;
        let authorization = if let Some(token) = req.api_credential() {
            self.access
                .as_ref()
                .ok_or(Fault::Unauthorized)
                .and_then(|access| access.machine(&self.backend.store, token))
                .and_then(|identity| {
                    if route.target.is_access()
                        || route.target.is_webrtc()
                        || route.target.is_voice()
                        || route.target.is_commissioning()
                        || status_upgrade
                    {
                        return Err(Fault::Forbidden);
                    }
                    Ok(Some(identity))
                })
        } else if let Some((access, principal)) = self.access.as_ref().zip(req.browser_principal())
        {
            access.browser_authority(principal).and_then(|authority| {
                access::route_authority(&authority, route.target, params, &req.method)?;
                if rel == "/" && req.method == Method::GET {
                    browser_permissions = Some((
                        authority.capabilities(),
                        authority.permits(access::Permission::AccountAdministration, None),
                        authority.can_commission(),
                    ));
                }
                access::browser_actor(&authority).map(Some)
            })
        } else {
            Ok(None)
        };
        match authorization {
            Ok(Some(identity)) => req.actor = identity,
            Ok(None) => {}
            Err(fault) => {
                let mut reply = send_error(fault);
                if machine && fault == Fault::Unauthorized {
                    reply
                        .headers_mut()
                        .insert("www-authenticate", "Bearer".parse().expect("challenge"));
                }
                req.respond(reply);
                return;
            }
        }
        let _foreground = (!matches!(route.target, Target::StatusSnapshot | Target::StatusStream))
            .then(|| self.runtime.user_activity())
            .flatten();
        if route.target.is_voice() {
            if !accepts(&req.headers, media) {
                let reply = send_error(Fault::Accept);
                req.respond(reply);
            } else if let Err(error) = self
                .voicemail
                .as_ref()
                .expect("routed mailbox owner")
                .submit(req)
            {
                let (TrySendError::Full(req) | TrySendError::Disconnected(req)) = *error;
                worker_unavailable(req);
            }
            return;
        }
        if route.target.is_access() && req.method == Method::GET {
            let reply = if !accepts(&req.headers, media) {
                send_error(Fault::Accept)
            } else {
                self.access
                    .as_ref()
                    .expect("routed access owner")
                    .request(&self.api, &self.backend, &req, route, params)
                    .unwrap_or_else(send_error)
            };
            req.respond(reply);
            return;
        }
        if matches!(route.target, Target::StatusSnapshot | Target::StatusStream) {
            if route.target == Target::StatusSnapshot && !accepts(&req.headers, media) {
                let reply = send_error(Fault::Accept);
                req.respond(reply);
                return;
            }
            if req.method != Method::GET {
                let reply = send_error(Fault::Method);
                req.respond(reply);
                return;
            }
            if let Err(TrySendError::Full(req) | TrySendError::Disconnected(req)) = self
                .status_projection
                .send
                .as_ref()
                .expect("running status projection")
                .try_send(req)
            {
                worker_unavailable(req);
            }
            return;
        }
        if route.target.is_webrtc() {
            let reply = if !route.methods.contains(&req.method.as_str()) {
                send_error(Fault::Method)
            } else if !accepts(&req.headers, media) {
                send_error(Fault::Accept)
            } else {
                let present = self
                    .cached
                    .read()
                    .expect("management snapshot")
                    .as_ref()
                    .is_some_and(|cached| params.present(route, &cached.registry));
                self.webrtc
                    .as_ref()
                    .expect("routed WebRTC signaling owner")
                    .lock()
                    .expect("WebRTC signaling owner")
                    .request(
                        &req,
                        route,
                        params,
                        &self.api,
                        &self.runtime.observed(),
                        present,
                    )
                    .unwrap_or_else(send_error)
            };
            req.respond(reply);
            return;
        }
        let result = (|| {
            if !route.methods.contains(&req.method.as_str()) {
                return Err(Fault::Method);
            }
            let page = pagination(req.target.query(), route, &req.method)?;
            if !accepts(&req.headers, media) {
                return Err(Fault::Accept);
            }
            if matches!(route.target, Target::SpeechVoices | Target::SpeechVoice)
                && req.method == Method::GET
            {
                return self
                    .backend
                    .speech_voice_request(&req, route, params)
                    .map(Some);
            }
            if matches!(route.target, Target::Maintenance | Target::MaintenanceLease) {
                return self.backend.lease_request(&req, route, params).map(Some);
            }
            if req.method == Method::GET && route.target.is_commissioning() {
                return self
                    .backend
                    .read_commissioning(&req, route, params)
                    .map(Some);
            }
            if req.method != Method::GET {
                return Ok(None);
            }
            if route.target.is_radio_preview() {
                return self.backend.radio_preview(&req, route, params).map(Some);
            }
            // Storage observations are made on the separate management thread. During a
            // pending write/adoption, serve the last completed inspection immediately.
            if (matches!(
                route.target,
                Target::Health
                    | Target::Changes
                    | Target::Desired
                    | Target::Storage
                    | Target::LastKnownGood
            ) || (route.view == Some(rpt_advanced_core::management::routes::View::Status)))
                && !self.busy.load(std::sync::atomic::Ordering::Acquire)
            {
                let _ = self.backend.refresh(false);
            }
            let cache = self.cached.read().expect("management snapshot").clone();
            let operation = matches!(route.target, Target::Operations | Target::Operation);
            let mut body = if operation {
                let ledger = self.backend.operation_snapshot()?;
                if route.target == Target::Operations {
                    ledger.index(&self.api, self.boot)
                } else {
                    ledger.document(
                        &self.api,
                        params.boot.ok_or(Fault::Missing)?,
                        params.request.ok_or(Fault::Missing)?,
                    )?
                }
            } else {
                self.api.read(
                    route,
                    params,
                    rel,
                    cache.as_deref(),
                    &self.runtime.observed(),
                    page,
                )?
            };
            if let Some((permissions, administers_accounts, can_commission)) = browser_permissions {
                if !can_commission {
                    body["_links"]
                        .as_object_mut()
                        .expect("root HAL links")
                        .remove("rpt:commissioning");
                }
                body["permissions"] = permissions;
                if !administers_accounts {
                    let links = body["_links"].as_object_mut().expect("root HAL links");
                    for relation in [
                        "rpt:access-users",
                        "rpt:access-roles",
                        "rpt:access-role-groups",
                        "rpt:api-keys",
                    ] {
                        links.remove(relation);
                    }
                }
            }
            let revision = if operation {
                ""
            } else {
                cache.as_ref().map_or("", |s| s.revision.as_str())
            };
            Ok(Some(validated_response(
                req.target.as_str(),
                revision,
                body,
                route,
                media,
            )))
        })();
        match result {
            Err(e) => {
                let reply = send_error(e);
                req.respond(reply);
            }
            Ok(Some(reply)) => req.respond(reply),
            Ok(None) if matches!(route.target, Target::SpeechVoices | Target::SpeechVoice) => {
                let busy = send_error(Fault::Conflict);
                if let Err(error) = self.voice_requests.submit(req) {
                    let (TrySendError::Full(req) | TrySendError::Disconnected(req)) = *error;
                    req.respond(busy);
                }
            }
            Ok(None) => {
                let busy = send_error(if route.target == Target::Operation {
                    Fault::Unavailable
                } else {
                    Fault::Conflict
                });
                if self
                    .busy
                    .compare_exchange(
                        false,
                        true,
                        std::sync::atomic::Ordering::AcqRel,
                        std::sync::atomic::Ordering::Acquire,
                    )
                    .is_err()
                {
                    req.respond(busy);
                    return;
                }
                if let Err(
                    TrySendError::Full(WriteRequest::Http(req))
                    | TrySendError::Disconnected(WriteRequest::Http(req)),
                ) = self
                    .send
                    .as_ref()
                    .expect("running coordinator")
                    .try_send(WriteRequest::Http(Box::new(req)))
                {
                    self.busy.store(false, std::sync::atomic::Ordering::Release);
                    req.respond(busy);
                }
            }
        }
    }
}
impl<R> Drop for Coordinator<R> {
    fn drop(&mut self) {
        self.backend
            .stopping
            .store(true, std::sync::atomic::Ordering::Release);
        self.voice_requests.stop();
        self.status_projection.stop();
        self.send.take();
        let _ = self.worker.take().expect("running coordinator").join();
    }
}

/// Bind a successful read to the target, selected revision and exact representation.
fn validated_response(
    target: &str,
    revision: &str,
    body: Value,
    route: &Route,
    media: &'static str,
) -> Response<Vec<u8>> {
    let tag = validator(target, revision, &body);
    let mut reply = response(StatusCode::OK, body, Some(route), media);
    reply
        .headers_mut()
        .insert("etag", tag.parse().expect("digest validator"));
    reply
}

fn response(
    status: StatusCode,
    body: Value,
    r: Option<&Route>,
    media: &'static str,
) -> Response<Vec<u8>> {
    json_response(status, &body, r, media)
}

fn json_response(
    status: StatusCode,
    body: &impl serde::Serialize,
    r: Option<&Route>,
    media: &'static str,
) -> Response<Vec<u8>> {
    let mut reply = Response::new(serde_json::to_vec(body).expect("serializable HAL JSON"));
    *reply.status_mut() = status;
    let headers = reply.headers_mut();
    headers.insert("content-type", media.parse().expect("known media"));
    headers.insert("cache-control", "no-store".parse().expect("cache policy"));
    if let Some(r) = r {
        headers.insert(
            "allow",
            r.methods.join(", ").parse().expect("known methods"),
        );
        if r.methods.contains(&"PATCH") {
            headers.insert(
                "accept-patch",
                "application/json-patch+json".parse().expect("patch media"),
            );
        }
    }
    reply
}
fn error_response(
    api: &Api,
    relative: &str,
    profile: &str,
    error: Fault,
    r: Option<&Route>,
) -> Response<Vec<u8>> {
    let (status, code) = error.wire();
    response(
        status,
        serde_json::to_value(openapi::ManagementError {
            error: code,
            links: api.links(relative, profile),
        })
        .expect("serializable error"),
        r,
        "application/hal+json",
    )
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").expect("string write");
    }
    out
}

fn validator(target: &str, revision: &str, body: &Value) -> String {
    // Length-prefix arbitrary path, revision and representation for unambiguous digest input.
    let bytes = serde_json::to_vec(&(target, revision, body)).expect("public validator input");
    let mut tag = String::with_capacity(66);
    tag.push('"');
    for byte in artifact_sha256(&bytes) {
        write!(tag, "{byte:02x}").expect("string write");
    }
    tag.push('"');
    tag
}
fn require(headers: &HeaderMap, tag: &str) -> Result<(), Fault> {
    let values = headers.get_all("if-match");
    if values.iter().next().is_none() {
        return Err(Fault::PreconditionRequired);
    }
    if values
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| v.trim() == tag)
    {
        Ok(())
    } else {
        Err(Fault::PreconditionFailed)
    }
}
fn accepts(headers: &HeaderMap, media: &str) -> bool {
    let values = headers.get_all("accept");
    let media_type = media.split('/').next().unwrap_or_default();
    values.iter().next().is_none()
        || values
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|range| {
                let range = range.trim();
                range.eq_ignore_ascii_case(media)
                    || range
                        .strip_suffix("/*")
                        .is_some_and(|kind| kind == "*" || kind.eq_ignore_ascii_case(media_type))
            })
}
fn pagination(
    query: Option<&str>,
    r: &Route,
    method: &Method,
) -> Result<Option<(usize, usize)>, Fault> {
    let Some(query) = query else { return Ok(None) };
    if method != Method::GET
        || !matches!(
            r.target,
            Target::Collection(_) | Target::Peers | Target::Calls
        )
    {
        return Err(Fault::Malformed);
    }
    let mut offset = None;
    let mut limit = None;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        let val = v.parse::<usize>().map_err(|_| Fault::Malformed)?;
        match k.as_ref() {
            "offset" if offset.is_none() => offset = Some(val),
            "limit" if limit.is_none() && (1..=100).contains(&val) => limit = Some(val),
            _ => return Err(Fault::Malformed),
        }
    }
    Ok(Some((offset.unwrap_or(0), limit.unwrap_or(20))))
}

#[cfg(test)]
mod request_validation_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn host_reload_releases_admission_when_its_worker_cannot_accept_work() {
        let (writer, requests) = mpsc::sync_channel(1);
        let writer = Arc::new(writer);
        let busy = Arc::new(AtomicBool::new(false));
        let mut reload = HostReload {
            writer: StationWriter {
                writer: Arc::downgrade(&writer),
                busy: Arc::clone(&busy),
            },
            receipt: None,
        };
        assert_eq!(reload.poll(), Ok(true));

        assert_eq!(reload.begin(), Ok(()));
        assert_eq!(reload.begin(), Err(Fault::Conflict));
        assert_eq!(reload.poll(), Ok(false));
        let WriteRequest::HostReload(receipt) = requests.try_recv().unwrap() else {
            panic!("expected a host reload request");
        };
        busy.store(false, Ordering::Release);
        receipt.send(Err(Fault::Storage)).unwrap();
        assert_eq!(reload.poll(), Err(Fault::Storage));
        assert_eq!(reload.poll(), Ok(true));

        assert_eq!(reload.begin(), Ok(()));
        drop(requests);
        assert_eq!(reload.poll(), Err(Fault::DurabilityUnknown));
        busy.store(false, Ordering::Release);
        assert_eq!(reload.begin(), Err(Fault::Unavailable));
        assert!(!busy.load(Ordering::Acquire));
        assert_eq!(reload.poll(), Ok(true));
        drop(writer);
        assert_eq!(reload.begin(), Err(Fault::Unavailable));
    }

    #[test]
    fn configuration_faults_preserve_distinct_recovery_states() {
        for (error, status, code) in [
            (
                TransactionError::ExternalEdit,
                StatusCode::CONFLICT,
                "conflict",
            ),
            (
                TransactionError::InvalidCandidate,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_resource",
            ),
            (
                TransactionError::SecretsUnavailable,
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
            ),
            (
                TransactionError::StorageFault,
                StatusCode::SERVICE_UNAVAILABLE,
                "storage_fault",
            ),
            (
                TransactionError::DurabilityUnknown,
                StatusCode::SERVICE_UNAVAILABLE,
                "durability_unknown",
            ),
        ] {
            assert_eq!(Fault::from(error).wire(), (status, code), "{error:?}");
        }
    }

    #[test]
    fn each_representation_accepts_only_its_own_media_ranges() {
        let api = Api::with_service_owners("/review/v1", false, false, false, true).unwrap();
        let (audio, _) = api
            .lookup("/review/v1/voice-messaging/sessions/f7000000-0000-4000-8000-000000000001/messages/f7000000-0000-4000-8000-000000000002/audio/")
            .unwrap();
        let (ports, _) = api.lookup("/review/v1/status/ports/").unwrap();
        let audio = openapi::media(audio);
        let hal = openapi::media(ports);
        assert_eq!((audio, hal), ("audio/ogg", "application/hal+json"));
        let mut headers = HeaderMap::new();
        assert!(accepts(&headers, audio) && accepts(&headers, hal));
        for (value, audio_expected, hal_expected) in [
            ("application/*", false, true),
            ("Audio/*", true, false),
            ("*/*", true, true),
            ("video/*, AUDIO/OGG", true, false),
            ("application/json", false, false),
            ("\u{00e9}", false, false),
        ] {
            headers.insert("accept", value.parse().unwrap());
            assert_eq!(
                accepts(&headers, audio),
                audio_expected,
                "{value} for audio"
            );
            assert_eq!(accepts(&headers, hal), hal_expected, "{value} for HAL");
        }
        headers.append("accept", "application/hal+json".parse().unwrap());
        assert!(accepts(&headers, hal));
    }

    #[test]
    fn only_readable_collections_accept_one_bounded_page_request() {
        let api = Api::new("/review/v1").unwrap();
        let (ports, _) = api.lookup("/review/v1/status/ports/").unwrap();
        let (site, _) = api.lookup("/review/v1/status/site/").unwrap();
        for (query, expected) in [
            ("offset=52", (52, 20)),
            ("limit=100", (0, 100)),
            ("limit=1&offset=0", (0, 1)),
        ] {
            assert_eq!(
                pagination(Some(query), ports, &Method::GET),
                Ok(Some(expected))
            );
        }
        for malformed in [
            "offset=-1",
            "offset=2&offset=3",
            "limit=1&limit=2",
            "limit=0",
            "limit=101",
            "unexpected=1",
        ] {
            assert_eq!(
                pagination(Some(malformed), ports, &Method::GET),
                Err(Fault::Malformed),
                "{malformed}"
            );
        }
        assert_eq!(
            pagination(Some("limit=1"), site, &Method::GET),
            Err(Fault::Malformed)
        );
        assert_eq!(
            pagination(Some("limit=1"), ports, &Method::PATCH),
            Err(Fault::Malformed)
        );
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use crate::configuration_transaction::tests::{
        RuntimeFixture, with_confirmed_management_store,
    };
    use rpt_advanced_core::config::resources::manifest::ContentHash;

    #[test]
    fn store_open_rejects_writer_lease_when_descriptors_are_exhausted() {
        use rpt_advanced_core::runtime::RuntimeError;
        use std::{env, fs::File, path::Path, process::Command};

        const CHILD: &str = "RPTADV_TEST_MANAGEMENT_WRITER_DESCRIPTOR_LIMIT";
        const SELECTOR: &str = "management::selection_tests::store_open_rejects_writer_lease_when_descriptors_are_exhausted";
        if env::var_os(CHILD).is_none() {
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", SELECTOR, "--test-threads=1"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        with_confirmed_management_store(|store| {
            let previous = env::current_dir().unwrap();
            let path = store.path.clone();
            let (identity, limits) = (store.trusted, store.limits);
            drop(store);
            env::set_current_dir(&path).unwrap();

            let mut original = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: the exact test child owns its soft descriptor limit and cwd.
            assert_eq!(
                unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut original) },
                0
            );
            let limited = libc::rlimit {
                rlim_cur: original.rlim_cur.min(64),
                ..original
            };
            // SAFETY: only reduce the soft limit, leaving the hard limit unchanged.
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limited) }, 0);
            let mut retained = Vec::new();
            loop {
                match File::open("/dev/null") {
                    Ok(file) => retained.push(file),
                    Err(error) => {
                        assert_eq!(error.raw_os_error(), Some(libc::EMFILE));
                        break;
                    }
                }
            }
            drop(retained.pop().unwrap());
            let current = Path::new(".");
            let files = WorkingFiles::open(current).unwrap();
            assert_eq!(files.try_writer_lease().err(), Some(CaptureError::Io));
            drop(files);
            let result = ManagedStore::open(current, identity, limits);

            drop(retained);
            // SAFETY: restore the original soft limit within the unchanged hard limit.
            assert_eq!(
                unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &original) },
                0
            );
            env::set_current_dir(previous).unwrap();
            assert_eq!(result.err(), Some(RuntimeError::Preparation));
            let reopened = ManagedStore::open(&path, identity, limits).unwrap();
            assert!(reopened.writer.read().unwrap().is_some());
            let guard = reopened.files.try_edit().unwrap();
            let selected = Transaction::new(&guard, limits).inspect().unwrap();
            assert_eq!(selected.state.activation, Activation::Confirmed);
        });
    }

    #[test]
    fn adoption_receipt_preserves_recordings_while_the_selected_projection_is_invalid() {
        use crate::configuration_transaction::tests::fix1_keys;
        use std::fs;

        if fix1_keys(concat!(
            "management::selection_tests::",
            "adoption_receipt_preserves_recordings_while_the_selected_projection_is_invalid"
        )) {
            return;
        }
        with_confirmed_management_store(|store| {
            let runtime = Arc::new(RuntimeFixture::default());
            let app = Coordinator::new(
                Arc::clone(&store),
                KeyId::new("example").unwrap(),
                "/api/v1",
                Arc::clone(&runtime),
            )
            .unwrap();
            let selected = {
                let guard = store.files.try_edit().unwrap();
                Transaction::new(&guard, store.limits).inspect().unwrap()
            };
            assert_eq!(selected.status, StartupStatus::Ready);
            let revision = selected.state.desired.revision.as_str();
            let healthy = Arc::clone(&app.cached.read().unwrap().as_ref().unwrap().views);
            assert!(healthy.result.is_ok());
            let set_views = |views| {
                *app.cached.write().unwrap() =
                    Some(Arc::new(Snapshot::from_selected(&selected, views)));
            };
            set_views(Arc::new(PreparedViews {
                selection: healthy.selection.clone(),
                result: Err(Fault::Invalid),
                credential_slots: healthy.credential_slots.clone(),
            }));
            let voice = store.voice_root();
            fs::create_dir(&voice).unwrap();
            let orphan = voice.join(format!("announcement-{}.opus", fresh().unwrap()));
            let original = b"unreferenced recording fixture";
            fs::write(&orphan, original).unwrap();

            app.backend
                .finish_adoption(revision, Activation::Confirmed)
                .unwrap();
            assert!(runtime.report_contains_inhibit(revision, Fault::Invalid));
            assert_eq!(fs::read(&orphan).unwrap(), original);

            set_views(healthy);
            app.backend
                .finish_adoption(revision, Activation::Confirmed)
                .unwrap();
            assert!(!orphan.exists());
            fs::remove_dir(voice).unwrap();
        });
    }

    #[test]
    fn listener_health_reports_preserve_the_published_configuration() {
        use rptadv_peer_support::https::TransportEvent;

        with_confirmed_management_store(|store| {
            let runtime = Arc::new(RuntimeFixture::default());
            let app = Coordinator::new(
                store,
                KeyId::new("example").unwrap(),
                "/api/v1",
                Arc::clone(&runtime),
            )
            .unwrap();
            let selected = app.backend.cached.read().unwrap().clone().unwrap();

            app.report_listener_events(std::iter::empty());
            assert!(runtime.transport_events().is_empty());

            let events = [
                TransportEvent::AcceptFailed,
                TransportEvent::AcceptRecovered,
                TransportEvent::ConnectionTaskFailed,
            ];
            app.report_listener_events(events);
            assert_eq!(runtime.transport_events(), events);
            let current = app.backend.cached.read().unwrap().clone().unwrap();
            assert!(Arc::ptr_eq(&selected, &current));
        });
    }

    #[test]
    fn final_admission_requires_both_selected_manifest_and_captured_state() {
        with_confirmed_management_store(|store| {
            let runtime = Arc::new(RuntimeFixture::default());
            let app = Coordinator::new(
                Arc::clone(&store),
                KeyId::new("example").unwrap(),
                "/api/v1",
                Arc::clone(&runtime),
            )
            .unwrap();
            let guard = store.files.try_edit().unwrap();
            let tx = Transaction::new(&guard, store.limits);
            let selected = tx.inspect().unwrap();
            let current = selected.state.desired.clone();
            let other_hash = ContentHash::from_bytes([23; 32]);
            assert_ne!(other_hash, selected.digest);
            assert_ne!(other_hash, current.sha256);
            app.backend
                .admit_selected(&tx, &current, false, None, Some(selected.digest))
                .unwrap();

            let mismatched_manifest = ManifestRef {
                sha256: other_hash,
                ..current.clone()
            };
            for (expected, digest) in [
                (&mismatched_manifest, selected.digest),
                (&current, other_hash),
            ] {
                assert_eq!(
                    app.backend
                        .admit_selected(&tx, expected, false, None, Some(digest)),
                    Err(Fault::Unavailable),
                );
                assert!(
                    runtime.report_contains_inhibit(
                        current.revision.as_str(),
                        Fault::DurabilityUnknown,
                    )
                );
                assert_eq!(tx.inspect().unwrap().state.desired, current);
            }
        });
    }

    #[test]
    fn a_stale_activation_receipt_fences_writes_without_changing_the_selected_revision() {
        with_confirmed_management_store(|store| {
            let runtime = Arc::new(RuntimeFixture::default());
            let app = Coordinator::new(
                Arc::clone(&store),
                KeyId::new("example").unwrap(),
                "/api/v1",
                Arc::clone(&runtime),
            )
            .unwrap();
            let selected = {
                let guard = store.files.try_edit().unwrap();
                Transaction::new(&guard, store.limits).inspect().unwrap()
            };
            let stale = fresh().unwrap().to_string();
            assert_ne!(stale, selected.state.desired.revision.as_str());
            assert_eq!(
                app.backend.finish_adoption(&stale, Activation::Confirmed),
                Err(Fault::DurabilityUnknown),
            );
            assert!(runtime.report_contains_inhibit(&stale, Fault::DurabilityUnknown));

            let guard = store.files.try_edit().unwrap();
            let tx = Transaction::new(&guard, store.limits);
            let fenced = tx.inspect().unwrap();
            assert!(fenced.bookkeeping_fault);
            assert_eq!(fenced.digest, selected.digest);
            assert_eq!(fenced.state.activation, Activation::Confirmed);
            assert_eq!(
                app.backend
                    .admit_selected(&tx, &fenced.state.desired, false, None, None),
                Err(Fault::Unavailable),
            );
        });
    }
}

#[cfg(test)]
mod save_progress_tests {
    use super::*;

    #[test]
    fn warnings_follow_only_an_active_overdue_phase() {
        let progress = SaveProgress::default();
        let start = Instant::now();
        {
            let save = progress.track();
            assert_eq!(progress.overdue(start), None);
            let overdue = Instant::now() + std::time::Duration::from_secs(2);
            assert_eq!(progress.overdue(overdue), Some("validate candidate"));
            assert_eq!(progress.overdue(overdue), None);

            save.enter("prepare credential owners");
            let overdue = Instant::now() + std::time::Duration::from_secs(2);
            assert_eq!(progress.overdue(overdue), Some("prepare credential owners"));
            save.enter("publish selected revision");
        }
        assert_eq!(
            progress.overdue(Instant::now() + std::time::Duration::from_secs(2)),
            None
        );
    }
}

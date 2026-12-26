//! Shared EchoLink C records; packet-library and runtime objects never cross this boundary.
use std::{ffi::c_void, mem::size_of, ptr};
#[path = "abi/observation.rs"]
mod observation;
pub use observation::{AccountObservation, JitterObservation, PeerObservation, ProxyObservation};

/// Bounded operation outcome; Full does not consume input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Status {
    /// Completed successfully.
    Ok = 0,
    /// Waiting for readiness, not a terminal failure.
    Pending = 1,
    /// Capacity exhausted without consuming the offered input.
    Full = 2,
    /// Capability is unavailable.
    Unsupported = 3,
    /// Invalid sized record, argument or byte span.
    Invalid = 4,
    /// Handle's session is closed.
    Closed = 5,
    /// Unrecoverable owner/setup failure.
    Failed = 6,
}

/// Borrowed bytes, valid for the duration of the enclosing operation.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct ByteSpan {
    /// Readable bytes; null permitted only for zero length.
    pub data: *const u8,
    /// Number of readable bytes.
    pub length: usize,
}
impl Default for ByteSpan {
    fn default() -> Self {
        Self {
            data: ptr::null(),
            length: 0,
        }
    }
}

/// Borrowed contiguous list of byte spans.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct StringList {
    /// List pointer; null permitted only when count is zero.
    pub items: *const ByteSpan,
    /// Number of list entries.
    pub count: usize,
}
impl Default for StringList {
    fn default() -> Self {
        Self {
            items: ptr::null(),
            count: 0,
        }
    }
}

/// One provider-owned worker pool; created off audio and retained by all accounts.
#[repr(C)]
pub struct Context {
    _private: [u8; 0],
}
/// Opaque account, released only after its owners and callbacks have stopped.
#[repr(C)]
pub struct Account {
    _private: [u8; 0],
}
/// Opaque provider-created QSO; its definition is private to this DSO.
#[repr(C)]
pub struct Qso {
    _private: [u8; 0],
}
/// Opaque serial-step registration, retained until detach returns.
#[repr(C)]
pub struct Registration {
    _private: [u8; 0],
}

/// Context setup: zero workers selects available CPUs clamped to one through four.
#[repr(C)]
pub struct RuntimeConfig {
    /// Complete readable record size.
    pub struct_size: u32,
    /// Must be one.
    pub abi_version: u32,
    /// Explicit worker count 1..256 or zero for the default.
    pub worker_threads: u32,
    /// Optional complete resource tail: path to the released GSM codec DSO.
    /// All three empty retains lifecycle-only preparation; GSM and jitter are
    /// required together for enabled accounts. Older 12-byte prefixes stay valid.
    pub gsm_library: ByteSpan,
    /// Optional released narrowband Speex DSO; empty retains mandatory GSM only.
    pub speex_library: ByteSpan,
    /// Released packet-jitter adapter DSO, retained through final QSO destruction.
    pub jitter_library: ByteSpan,
}
impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            struct_size: size_of::<Self>() as u32,
            abi_version: 1,
            worker_threads: 0,
            gsm_library: ByteSpan::default(),
            speex_library: ByteSpan::default(),
            jitter_library: ByteSpan::default(),
        }
    }
}

/// Station metadata only; none of these values change radio hardware.
#[derive(Default)]
#[repr(C)]
pub struct StationMetadata {
    /// UTF-8 station name.
    pub name: ByteSpan,
    /// UTF-8 location.
    pub location: ByteSpan,
    /// Contact email.
    pub email: ByteSpan,
    /// Station information, never a controller command.
    pub status_message: ByteSpan,
    /// Decimal degrees north.
    pub latitude: f64,
    /// Decimal degrees east.
    pub longitude: f64,
    /// Advertised RF frequency in MHz.
    pub frequency_mhz: f64,
    /// Advertised CTCSS tone frequency in Hz.
    pub tone_hz: f64,
    /// Advertised power in watts.
    pub power_w: f64,
    /// Antenna height in metres.
    pub antenna_height_m: f64,
    /// Advertised antenna gain in dB.
    pub antenna_gain_db: f64,
    /// Antenna direction in degrees, 0..360 (north at zero); -1 is omnidirectional.
    pub antenna_direction_deg: f64,
}

/// Selected account transport; secrets are deliberately separate.
#[derive(Default)]
#[repr(C)]
pub struct TransportConfig {
    /// Direct=0, standard TCP Proxy=1.
    pub kind: u32,
    /// Local IPv4 bind address.
    pub bind_address: ByteSpan,
    /// Direct UDP audio port; control is audio_port+1.
    pub audio_port: u16,
    /// Proxy TCP port, normally 8100.
    pub proxy_port: u16,
    /// Proxy hostname; not a generic HTTP proxy.
    pub proxy_host: ByteSpan,
    /// Ordered directory hostnames.
    pub directory_servers: StringList,
}

/// Resolved account limits, deadlines, gains and announcement policy.
#[derive(Default)]
#[repr(C)]
pub struct AccountPolicy {
    /// Maximum admitted QSOs.
    pub max_stations: u32,
    /// Separate pending unauthenticated-handshake budget.
    pub max_pending_handshakes: u32,
    /// Time between control heartbeats.
    pub heartbeat_interval_ms: u32,
    /// Valid-packet liveness timeout.
    pub heartbeat_timeout_ms: u32,
    /// Initial QSO setup timeout.
    pub connect_timeout_ms: u32,
    /// Directory connect/read operation deadline.
    pub directory_timeout_ms: u32,
    /// Directory login refresh interval.
    pub registration_refresh_ms: u32,
    /// Normal directory snapshot refresh interval.
    pub directory_refresh_ms: u32,
    /// Failed-directory retry interval.
    pub directory_retry_ms: u32,
    /// Maximum age for new-call directory authentication.
    pub directory_freshness_ms: u32,
    /// Receive gain in dB applied once at the protocol edge.
    pub receive_gain_db: f64,
    /// Transmit gain in dB applied once at the protocol edge.
    pub transmit_gain_db: f64,
    /// Off=0, node=1, callsign=2, both=3.
    pub announcement: u32,
    /// Off=0, on=1, follow=2, demand=3.
    pub telemetry: u32,
    /// Nonzero permits authorized runtime telemetry selection.
    pub telemetry_dynamic: u32,
    /// Normalized wildcard allow patterns.
    pub allow: StringList,
    /// Deny patterns take precedence.
    pub deny: StringList,
}

/// Fully resolved per-node configuration, borrowed during prepare/reconfigure.
#[repr(C)]
pub struct AccountConfig {
    /// Complete readable record size.
    pub struct_size: u32,
    /// Must be one.
    pub abi_version: u32,
    /// Disabled=0, enabled=1.
    pub enabled: u32,
    /// Complete real EchoLink ID, not an ASL alias.
    pub node_number: u32,
    /// Owning controller node.
    pub local_node: ByteSpan,
    /// Validated station callsign including -L/-R suffix if applicable.
    pub callsign: ByteSpan,
    /// Advertised station metadata.
    pub station: StationMetadata,
    /// Selected transport.
    pub transport: TransportConfig,
    /// Controller-resolved policy and timings.
    pub policy: AccountPolicy,
    /// Optional IPv4/DNS APRS endpoint with UDP port; empty disables publication.
    /// Appended in the coordinated unreleased account-record extension.
    pub aprs_server: ByteSpan,
}
impl Default for AccountConfig {
    fn default() -> Self {
        Self {
            struct_size: size_of::<Self>() as u32,
            abi_version: 1,
            enabled: 0,
            node_number: 0,
            local_node: ByteSpan::default(),
            callsign: ByteSpan::default(),
            station: StationMetadata::default(),
            transport: TransportConfig::default(),
            policy: AccountPolicy::default(),
            aprs_server: ByteSpan::default(),
        }
    }
}

/// Opt-in account record for a provider already verified to support timed reception.
///
/// The original ABI record remains its complete prefix. Use the timed account
/// preparation entry point so the FFI receives a pointer to the full record.
#[repr(C)]
pub struct TimedAccountConfig {
    pub(super) prefix: AccountConfig,
    receive_silence_timeout_ms: u32,
}

impl TimedAccountConfig {
    /// Set a positive quiet interval measured from an accepted original packet.
    pub fn new(mut prefix: AccountConfig, interval_ms: std::num::NonZeroU32) -> Self {
        prefix.struct_size = size_of::<Self>() as u32;
        Self {
            prefix,
            receive_silence_timeout_ms: interval_ms.get(),
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<AccountConfig>() == 360);
    assert!(std::mem::offset_of!(TimedAccountConfig, prefix) == 0);
    assert!(std::mem::offset_of!(TimedAccountConfig, receive_silence_timeout_ms) == 360);
    assert!(size_of::<TimedAccountConfig>() == 368);
};

/// Optional native entry point borrowing the full timed account record.
pub type PrepareTimed = unsafe extern "C" fn(
    *mut Context,
    *const TimedAccountConfig,
    *const AccountSecrets,
    *mut *mut Account,
) -> Status;

/// Optional v1 timing table exported separately from the legacy descriptor.
#[repr(C)]
pub struct TimingDescriptor {
    /// Declared readable byte extent of the companion table.
    pub struct_size: u32,
    /// Independent companion version.
    pub abi_version: u32,
    /// Synchronous preparation of a dormant timed account.
    pub account_prepare_timed: Option<PrepareTimed>,
}

/// Account-specific secrets; never printable or part of status/log records.
#[repr(C)]
pub struct AccountSecrets {
    /// Complete readable record size.
    pub struct_size: u32,
    /// Must be one.
    pub abi_version: u32,
    /// Directory password.
    pub directory_password: ByteSpan,
    /// Distinct Proxy password.
    pub proxy_password: ByteSpan,
}

/// Immutable connection identity, copied before another operation can retire it.
#[repr(C)]
pub struct PeerInfo {
    /// Caller-provided output record size.
    pub struct_size: u32,
    /// Must be one.
    pub abi_version: u32,
    /// Complete real EchoLink station ID.
    pub node_number: u32,
    /// Supported descriptor subset: network=2, source/prepared media=4, human text=8.
    /// Lifecycle bit1 is not a peer capability; hosts intersect complete advertised groups.
    pub capabilities: u32,
    /// Owning account generation.
    pub account_generation: u64,
    /// Exact QSO generation.
    pub qso_generation: u64,
    /// Validated callsign, stable until QSO destruction.
    pub callsign: ByteSpan,
    /// Owning controller node, stable until QSO destruction.
    pub local_node: ByteSpan,
    /// Observed incoming SDES endpoint as IPv4:port, stable until QSO destruction.
    /// Proxy framing supplies port zero. Empty for outbound calls.
    pub source: ByteSpan,
}

/// Borrowed account event; an incoming QSO's ownership is explicitly accepted or retained.
#[repr(C)]
pub struct Event {
    /// Complete record size.
    pub struct_size: u32,
    /// Status=0, pending QSO=1, terminal QSO=2.
    pub kind: u32,
    /// Provider-created QSO or null for account status.
    pub qso: *mut Qso,
    /// Account generation for kind0; QSO generation for kinds1/2.
    pub generation: u64,
    /// Value-free operation/termination status.
    pub status: Status,
    /// Incoming-only ownership acknowledgement, initialized to zero by the provider.
    /// Set to one before returning only when accepting ownership of `qso`; otherwise
    /// the provider retains/retires it. Null for events that transfer no ownership.
    pub taken: *mut u32,
}
/// Off-audio event callback. Must not unwind; copy borrowed data before returning.
pub type EventFn = unsafe extern "C" fn(*mut c_void, *const Event);
/// Serial peer turn; negative stops notification, detach waits for quiescence.
pub type StepFn = unsafe extern "C" fn(*mut c_void) -> i32;

/// Synchronous source-rate transfer to the product's existing inbound ring.
/// Callbacks must not reenter the same QSO; return only the accepted prefix.
#[repr(C)]
pub struct PcmSink {
    /// Complete readable record size.
    pub struct_size: u32,
    /// Exact ABI one.
    pub abi_version: u32,
    /// Borrowed only during peer_read, never retained by the provider.
    pub context: *mut c_void,
    /// Normalized 8 kHz PCM. Nonzero concealed means codec-native PLC and must
    /// bypass the in-band DTMF detector. No callback is made with empty PCM.
    pub audio: Option<unsafe extern "C" fn(*mut c_void, u64, *const f32, usize, u32) -> usize>,
    /// Ordered unresolved source gap; the product ring supplies fallback PLC.
    pub gap: Option<unsafe extern "C" fn(*mut c_void, u64, u32) -> u32>,
}

impl PcmSink {
    /// Copy only the original host source-sink prefix for an EchoLink provider.
    ///
    /// # Safety
    /// A nonnull pointer exposes its size/version prefix and the number of
    /// readable bytes it declares. Its callbacks remain live for this turn.
    pub unsafe fn from_host_prefix(raw: *const std::ffi::c_void) -> Result<Option<Self>, Status> {
        if raw.is_null() {
            return Ok(None);
        }
        let [bytes, version] = unsafe { raw.cast::<[u32; 2]>().read_unaligned() };
        if (bytes as usize) < std::mem::size_of::<Self>() || version != 1 {
            return Err(Status::Invalid);
        }
        // Echo's ABI1 record has the exact layout of the original host sink.
        let mut sink = unsafe { raw.cast::<Self>().read_unaligned() };
        sink.struct_size = std::mem::size_of::<Self>() as u32;
        Ok(Some(sink))
    }
}

/// Human text only; both spans are borrowed for this synchronous callback.
/// Sender is a represented label, not a substitute for the verified QSO identity.
pub type TextFn = unsafe extern "C" fn(*mut c_void, ByteSpan, ByteSpan);

/// Copied result of one bounded source-rate receive turn, not PCM occupancy.
#[repr(C)]
pub struct ReadResult {
    /// Complete writable record size.
    pub struct_size: u32,
    /// Exact ABI one.
    pub abi_version: u32,
    /// Idle=0, advanced=1, blocked=2, provider source drained=3.
    pub progress: u32,
    /// No edge=0, selected key=1, selected unkey=2; never raw contenders.
    pub activity: u32,
    /// Nonzero requests an explicit product-ring finite end. The product keeps
    /// its token and reports drained only after that exact token succeeds.
    pub finish_pending: u32,
    /// Connecting=0, connected=1, closing=2, closed=3.
    pub state: u32,
    /// Fresh directory identity of this turn's single human-text sender. Zero
    /// means unresolved; representation never grants QSO/command authority.
    pub represented_node_number: u32,
}
impl Default for ReadResult {
    fn default() -> Self {
        Self {
            struct_size: size_of::<Self>() as u32,
            abi_version: 1,
            progress: 0,
            activity: 0,
            finish_pending: 0,
            state: 0,
            represented_node_number: 0,
        }
    }
}

/// Versioned provider table. Null operation slots are not advertised as capabilities.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Descriptor {
    /// Complete table size.
    pub struct_size: u32,
    /// Exact ABI one.
    pub abi_version: u32,
    /// NUL-padded rptadv.echolink.v1.
    pub capability: [u8; 24],
    /// Lifecycle=1, account network=2, prepared media=4, text=8.
    pub capabilities: u64,
    /// Create one shared worker pool; failure clears output.
    pub context_create:
        Option<unsafe extern "C" fn(*const RuntimeConfig, *mut *mut Context) -> Status>,
    /// Release caller ownership; accounts retain their own runtime ownership.
    pub context_destroy: Option<unsafe extern "C" fn(*mut Context)>,
    /// Validate/copy configuration without login; failure clears output.
    pub account_prepare: Option<
        unsafe extern "C" fn(
            *mut Context,
            *const AccountConfig,
            *const AccountSecrets,
            *mut *mut Account,
        ) -> Status,
    >,
    /// Start account I/O off audio; callback data is borrowed only during invocation.
    pub account_activate:
        Option<unsafe extern "C" fn(*mut Account, Option<EventFn>, *mut c_void) -> Status>,
    /// Prepare/commit an account generation without touching other accounts.
    pub account_reconfigure: Option<
        unsafe extern "C" fn(*mut Account, *const AccountConfig, *const AccountSecrets) -> Status,
    >,
    /// Gate new work and stop this account; repeated stop is harmless.
    pub account_stop: Option<unsafe extern "C" fn(*mut Account) -> Status>,
    /// Release after stop and all borrowed callbacks finish; null is accepted.
    pub account_destroy: Option<unsafe extern "C" fn(*mut Account)>,
    /// Dial a real numeric EchoLink ID; failure clears QSO output.
    pub dial: Option<unsafe extern "C" fn(*mut Account, u32, *mut *mut Qso) -> Status>,
    /// Recheck provider-bound pending admission, not caller-supplied proof.
    pub validate_pending: Option<unsafe extern "C" fn(*const Qso, *mut PeerInfo) -> Status>,
    /// Copy the immutable peer identity/capability record.
    pub peer_info: Option<unsafe extern "C" fn(*const Qso, *mut PeerInfo) -> Status>,
    /// Borrow a QSO for one serial callback owner until detach.
    pub peer_attach: Option<
        unsafe extern "C" fn(
            *mut Context,
            *mut Qso,
            Option<StepFn>,
            *mut c_void,
            *mut *mut Registration,
        ) -> Status,
    >,
    /// Callback-safe nonblocking stop request.
    pub peer_stop: Option<unsafe extern "C" fn(*mut Registration)>,
    /// Stop and wait off executor; never invoke from the registered callback.
    pub peer_detach: Option<unsafe extern "C" fn(*mut Registration)>,
    /// Signal the existing peer owner without spawning per-packet tasks.
    pub peer_wake: Option<unsafe extern "C" fn(*mut Registration)>,
    /// Next product turn in relative nanoseconds; u64::MAX clears it.
    pub peer_set_deadline: Option<unsafe extern "C" fn(*mut Qso, u64) -> Status>,
    /// Release caller ownership off executor after stop/detach. Null is accepted.
    /// Required by the network group; older lifecycle-only prefixes need no tail.
    pub peer_destroy: Option<unsafe extern "C" fn(*mut Qso)>,
    /// Bounded receive turn. Completion0 is pending,1 acknowledges the exact
    /// played product token,2 explicitly discards a retired product generation.
    /// A completing turn rejects new PCM/gaps; they remain for the next read.
    /// Sink/text callbacks are synchronous and cannot reenter this QSO.
    pub peer_read: Option<
        unsafe extern "C" fn(
            *mut Qso,
            u32,
            *const PcmSink,
            Option<TextFn>,
            *mut c_void,
            *mut ReadResult,
        ) -> Status,
    >,
    /// Prepare at most one complete RTP packet outside audio. The final pointer
    /// is a complete writable released rptadv_codec_encode_result_v1 record;
    /// it stays opaque here so this leaf contract does not load codec bindings.
    pub peer_prepare_audio: Option<
        unsafe extern "C" fn(
            *mut Qso,
            *const f32,
            usize,
            *mut u8,
            usize,
            u32,
            *mut c_void,
        ) -> Status,
    >,
    /// Reset only encoder segment history, preserving connection RTP clocks.
    pub peer_reset_encoder: Option<unsafe extern "C" fn(*mut Qso) -> Status>,
    /// Admit already prepared RTP. Full/Pending consume nothing; retry the same
    /// bytes. Frame count and timestamp are the product's existing pacing hints.
    pub peer_send_prepared: Option<unsafe extern "C" fn(*mut Qso, ByteSpan, u32, u32) -> Status>,
    /// Copy this QSO's monotonic elapsed milliseconds for existing pacing.
    pub peer_elapsed_ms: Option<unsafe extern "C" fn(*const Qso, *mut u64) -> Status>,
    /// Send bounded human sender/body text, never ASL controller signaling.
    pub peer_send_text: Option<unsafe extern "C" fn(*mut Qso, ByteSpan, ByteSpan) -> Status>,
    /// Apply an inactive same-context snapshot off executor. Both handles remain
    /// owned; success exchanges its settings with the target's previous settings
    /// for rollback. Failure preserves the candidate and prior configuration.
    pub account_apply_prepared: Option<unsafe extern "C" fn(*mut Account, *mut Account) -> Status>,
    /// Copy account metadata off provider/audio executors; may wait on the
    /// existing account control owner, never while borrowing a peer.
    pub account_observe:
        Option<unsafe extern "C" fn(*const Account, *mut AccountObservation) -> Status>,
    /// Copy peer metadata only inside its registered serial step, including a
    /// closing turn. No mutable borrow may survive a callback into the host.
    pub peer_observe: Option<unsafe extern "C" fn(*const Qso, *mut PeerObservation) -> Status>,
}

//! Node transmit ownership and serialized producer-backed telemetry at 48 kHz.

mod announcement;
mod courtesy;
mod message;
mod observation;
mod parrot;
mod tail;
mod telemetry;
mod timeout;
mod voice_capture;
pub use tail::Tail;
use tail::TailPlanner;
pub use voice_capture::VoiceCaptureProgress;

#[cfg(test)]
mod tail_tests;

use crate::config::{ActivityIndicatorMode, ActivityIndicatorSettings};
use crate::{
    audio::PlaybackOutcome,
    config::resources::candidate::ResourceBinding,
    policy::{DuplexPolicy, IdentifierPolicy, IdentifierRule},
};
pub use announcement::Announcement;
use announcement::AnnouncementState;
use courtesy::CourtesyPlanner;
pub use courtesy::CourtesySettings;
pub use message::{MessageAttemptId, MessageCompletion, MessageRequest};
pub(crate) use message::{MessagePreparation, WarningRecipe};
pub use observation::{TelemetryObservation, TelemetryPhase};
pub use parrot::{CapturedParrot, ParrotLevels};
use parrot::{ParrotAck, ParrotCapture, ParrotLifecycle, ParrotRequest};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
pub use telemetry::{
    ActivitySnapshot, CommandWait, ControllerControl, ControllerError, MorseSettings,
    PlaybackDestination, PlaybackPolicy, PoliteBusy, PoliteDelivery, PoliteExpiry, PreparedMedia,
    StatusRejected,
};
use telemetry::{Source, TelemetryPlanner};
use timeout::TimeoutPolicy;

const ID_SPEECH_WAIT_MS: u64 = 2_000;

// The working cue is prepared on control and copied only into the RF programme.
fn prepare_working_tone(
    settings: ActivityIndicatorSettings,
    create: impl FnOnce(&str, i8) -> Result<crate::audio::ToneSequence, crate::audio::ToneError>,
) -> Box<[f32]> {
    if settings.mode != ActivityIndicatorMode::Tone {
        return Box::default();
    }
    let sequence = format!(
        "{}/{}",
        settings.frequency_hz,
        ActivityIndicatorSettings::TONE_MS
    );
    let Ok(mut tone) = create(&sequence, -24) else {
        return Box::default();
    };
    let mut pcm = vec![0.0; samples(ActivityIndicatorSettings::TONE_MS) as usize];
    let count = tone.render(&mut pcm);
    pcm.truncate(count);
    // Prevent a sharp edge when this short non-integral cycle ends.
    let edge = samples(2) as usize;
    for (index, sample) in pcm.iter_mut().enumerate() {
        let distance = index.min(count - index - 1);
        *sample *= distance.min(edge) as f32 / edge as f32;
    }
    pcm.into_boxed_slice()
}

const fn samples(ms: u64) -> u64 {
    ms.saturating_mul(48)
}

/// An identifier's prepared audio and existing interval/priority policy.
pub struct Identifier {
    /// Validated speech/file PCM and Morse fallback.
    pub media: PreparedMedia,
    /// Minimum interval or qualifying idle time for first-key IDs.
    pub interval_ms: u64,
    /// Higher priorities satisfy lower-priority IDs on completion.
    pub priority: i32,
    /// Join the per-node round-robin choice on a qualifying transmitter rising edge.
    pub first_key_only: bool,
    /// Periodic IDs can run without qualifying receiver activity.
    pub regardless_of_activity: bool,
    /// Bounded polite deferral; `None` disables deferral.
    pub polite_maximum_wait_ms: Option<u64>,
}

/// Resolved node timing and transmit settings; native audio is always 48 kHz.
#[derive(Default)]
pub struct ControllerSettings {
    /// Suppress programme and carrier from the local receiver before routing.
    pub receive_disabled: bool,
    /// Suppress local transmitter programme, PTT and tone demand.
    pub transmit_disabled: bool,
    /// Enable fixed-capacity receive burst capture for parrot playback.
    pub parrot_enabled: bool,
    /// Use the parrot as a local simplex repeater only while disconnected.
    pub parrot_unlinked_only: bool,
    /// Allow local receive while transmitting and repeat local receive audio.
    pub full_duplex: bool,
    /// Ordinary transmitter hang time.
    pub hang_ms: u64,
    /// Restrict transmitted CTCSS to received traffic and command responses.
    pub ctcss_encode_on_input: bool,
    /// Retain received-traffic CTCSS after unkey, bounded by transmitter hang.
    pub ctcss_hang_ms: u64,
    /// Maximum continuous keyed interval without any source unkey; zero disables.
    pub transmit_timeout_ms: u64,
    /// Suppress hang, release telemetry and Morse interruption through this limit; zero disables.
    pub kerchunk_max_ms: u64,
    /// Delay after unkey for courtesy tones and local command replies.
    pub courtesy_delay_ms: u64,
    /// Operator command waiting indication, including whether to hold PTT.
    pub activity_indicator: ActivityIndicatorSettings,
    /// Receive-active attenuation from -60 through 0 dB.
    pub telemetry_duck_db: i8,
    /// Status Morse fallback parameters.
    pub status_morse: MorseSettings,
}

/// Callback-local PCM scratch for the actual transmit mix and admitted receive contribution.
/// These spans are observations of the existing mix and do not participate in routing.
pub struct LocalTransmitBranches<'a> {
    /// Qualified local receive programme entering the station.
    pub station_input: &'a mut [f32],
    /// Voice admitted to the final controller combine.
    pub voice: &'a mut [f32],
    /// Locally routed public telemetry entering the ducking stage.
    pub public_telemetry_input: &'a mut [f32],
    /// Locally routed public telemetry immediately before the final combine.
    pub public_telemetry: &'a mut [f32],
    /// Public text scratch filled by the local media producer and gated before combine.
    pub incoming_text: &'a mut [f32],
    /// Actual local signaling replacement after the transmit gate.
    pub regeneration: &'a mut [f32],
    /// Mark the whole physical output span if it contains timing-sensitive media.
    pub preserve_timing: &'a mut bool,
}

impl LocalTransmitBranches<'_> {
    pub(crate) fn matches_transmit_len(&self, frames: usize) -> bool {
        [
            self.voice.len(),
            self.public_telemetry_input.len(),
            self.public_telemetry.len(),
            self.incoming_text.len(),
            self.regeneration.len(),
        ]
        .into_iter()
        .all(|len| len == frames)
    }
}

/// Callback-owned parrot fanout and per-sample addressed command replies.
pub(crate) struct ParrotOutput<'a> {
    pub samples: &'a mut [f32],
    pub active: &'a mut bool,
    pub replies: Option<&'a mut [PeerReplySample]>,
    /// Local-only finite signaling; real zero samples keep their gap timing.
    pub regeneration: Option<&'a [Option<f32>]>,
    /// Independent local speech, excluded from reply/broadcast/capture outputs.
    pub local_media: crate::link::LocalMedia<'a>,
    pub branches: Option<LocalTransmitBranches<'a>>,
}

/// A public telemetry sample can reach ordinary peer outputs or just WebRTC station monitors.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PublicTelemetry {
    Peers(f32),
    StationMonitor(f32),
}

/// Per-sample addressed media, independent of RF and ordinary mix-minus routing.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PeerReplySample {
    pub target: usize,
    pub sample: f32,
    /// Suppress ordinary traffic only after its input rings and detectors have advanced.
    pub suppress_repeat: bool,
    /// Public station media, separate from addressed command replies and RF signaling.
    pub broadcast: Option<PublicTelemetry>,
}

struct ProgramSample<'a> {
    parrot: &'a mut f32,
    parrot_active: &'a mut bool,
    reply: Option<&'a mut PeerReplySample>,
    regeneration: Option<f32>,
    local_media: Option<f32>,
    branches: Option<TransmitBranchSample<'a>>,
}

struct TransmitBranchSample<'a> {
    voice: &'a mut f32,
    public_telemetry_input: &'a mut f32,
    public_telemetry: &'a mut f32,
    incoming_text: &'a mut f32,
    regeneration: &'a mut f32,
}

/// Current policy state from the last completed transmit render.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransmitPolicyStatus {
    /// The configured, site or configuration inhibit was applied at render.
    pub inhibited: bool,
    /// The traffic watchdog is blocking ordinary programme.
    pub timed_out: bool,
    /// Ordinary traffic PTT remains asserted on hang with no new demand.
    pub traffic_holding: bool,
}

/// Release decision for the serial controller's qualified local receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalReceiveRelease {
    /// Number of admitted 48 kHz sample ticks from key to unkey.
    pub duration_samples: u64,
    /// The existing controller rule suppressed traffic hang and courtesy.
    pub kerchunk: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransmitClass {
    Programme,
    Timeout,
    Regeneration,
}

/// An automatic telemetry item whose enabled state can change during playback.
#[derive(Clone, Copy)]
pub(crate) enum AutomaticTelemetrySource {
    /// Station identification slot.
    Identifier(usize),
    /// Periodic announcement slot.
    Announcement(usize),
    /// Tail message slot.
    Tail(usize),
}

struct TelemetrySwitch {
    source: AutomaticTelemetrySource,
    requested: Arc<AtomicBool>,
    applied: bool,
}

/// Single audio-owner node aggregate; construction and media preparation belong to control.
///
/// Processing consumes elapsed native samples, never callback count or wall-clock time.
/// All configured media remains allocated until this controller is dropped off the audio path.
pub struct NodeController {
    configuration_inhibit: Option<Arc<AtomicBool>>,
    transmit_peak: crate::audio::PeakGuard,
    transmit_class: TransmitClass,
    settings: ControllerSettings,
    remote_non_fm: bool,
    remote_unqualified_open: bool,
    nonlocal_source_activity: bool,
    peer_interrupt_at: Option<u64>,
    duplex: DuplexPolicy,
    identifiers: IdentifierPolicy,
    ids: Vec<Identifier>,
    rules: Vec<IdentifierRule>,
    satisfied: Vec<u64>,
    first_due: Vec<u64>,
    id_speech_deadline: u64,
    working_tone: Box<[f32]>,
    working_since: Option<u64>,
    working_timed_out: bool,
    telemetry: TelemetryPlanner,
    telemetry_switches: Vec<TelemetrySwitch>,
    courtesy: CourtesyPlanner,
    announcements: Vec<AnnouncementState>,
    tails: TailPlanner,
    timeout: TimeoutPolicy,
    timeout_media: Option<[PreparedMedia; 2]>,
    activity: ActivitySnapshot,
    now: u64,
    receiver: bool,
    receive_gate_epoch: u64,
    linked: bool,
    receiver_key: u64,
    receiver_unkey: u64,
    local_receive_release: Option<LocalReceiveRelease>,
    last_activity: u64,
    key_idle: u64,
    keyed: bool,
    traffic_keyed: bool,
    traffic_holding: bool,
    transmit_inhibited: bool,
    exempt_release: bool,
    last_audio: u64,
    release_hang: u64,
    ctcss_hang_until: u64,
    ctcss_enabled: bool,
    release_pending: bool,
    suppress_release: bool,
    voice_capture: voice_capture::Writer,
    private_rf_receiving: bool,
    parrot_capture: Option<parrot::ParrotCapture>,
    parrot_media_epoch: u64,
    parrot_lifecycle: ParrotLifecycle,
    parrot_enabled_flag: Arc<AtomicBool>,
    parrot_pending_ack: Option<ParrotAck>,
}

impl NodeController {
    pub(crate) fn bind_configuration_gate(&mut self, gate: Arc<AtomicBool>) {
        self.configuration_inhibit = Some(gate);
    }

    /// Apply the rig's non-FM policy on the TX owner. Linked input may interrupt
    /// open receive; that receiver never repeats into its own transmitter.
    pub fn set_remote_non_fm(&mut self, enabled: bool) {
        self.remote_non_fm = enabled;
    }

    /// Publish the adapter's explicit open/no-qualifier source fact. Raw receive
    /// still drives rendering; only command-reply admission may disregard it.
    pub fn set_remote_unqualified_open(&mut self, enabled: bool) {
        self.remote_unqualified_open = enabled;
    }

    /// Publish peer/text activity independently of the local receive indication.
    /// The link mixer supplies the shortest remaining peer grace in samples
    /// on this TX owner before each render. Text alone has no peer timer.
    pub(crate) fn set_nonlocal_source_activity(&mut self, active: bool, remaining: Option<u64>) {
        self.nonlocal_source_activity = active;
        self.peer_interrupt_at = remaining.map(|delay| self.now.saturating_add(delay));
    }

    fn repeats_local(&self) -> bool {
        self.settings.full_duplex && !self.remote_non_fm
    }

    fn transmits_during_receive(&self) -> bool {
        self.settings.full_duplex || self.remote_non_fm
    }
    /// Validate immutable settings and allocate bounded queues and per-rule state on control.
    pub fn new(
        mut settings: ControllerSettings,
        ids: Vec<Identifier>,
        announcements: Vec<Announcement>,
        courtesy: CourtesySettings,
    ) -> Result<(Self, ControllerControl), ControllerError> {
        if settings.status_morse.speed_wpm == 0
            && settings.status_morse.frequency_hz == 0.0
            && settings.status_morse.level_db == 0
        {
            settings.status_morse = MorseSettings::default();
        }
        let durations = [
            settings.hang_ms,
            settings.ctcss_hang_ms,
            settings.transmit_timeout_ms,
            settings.kerchunk_max_ms,
            settings.courtesy_delay_ms,
            settings.activity_indicator.interval_ms,
        ];
        if !(-60..=0).contains(&settings.telemetry_duck_db)
            || settings.ctcss_hang_ms > settings.hang_ms
            || durations.iter().any(|d| *d > u64::MAX / 48)
            || settings.activity_indicator.interval_ms <= ActivityIndicatorSettings::TONE_MS
            || !(1..=ActivityIndicatorSettings::MAX_FREQUENCY_HZ)
                .contains(&settings.activity_indicator.frequency_hz)
            || ids.iter().any(|id| {
                id.interval_ms > u64::MAX / 48
                    || id.polite_maximum_wait_ms.is_some_and(|d| d > u64::MAX / 48)
            })
            || announcements.iter().any(|a| a.interval_ms > u64::MAX / 48)
            || courtesy
                .peers
                .iter()
                .any(|(name, _)| name.is_empty() || name.len() >= 64 || name.contains('\0'))
            || crate::audio::MorseRenderer::new(
                "E",
                settings.status_morse.speed_wpm,
                settings.status_morse.frequency_hz,
                settings.status_morse.level_db,
            )
            .is_err()
        {
            return Err(ControllerError);
        }
        let rules: Vec<_> = ids
            .iter()
            .map(|id| {
                IdentifierRule::new(
                    samples(id.interval_ms),
                    id.priority,
                    id.first_key_only,
                    id.regardless_of_activity,
                )
            })
            .collect();
        let identifiers = IdentifierPolicy::new(&rules);
        let satisfied = vec![0; ids.len()];
        let first_due = vec![0; ids.len()];
        let (telemetry, mut control, voice_capture) =
            TelemetryPlanner::new(settings.status_morse, settings.telemetry_duck_db);
        let (parrot_requests, parrot_acknowledgements, parrot_lifecycle) =
            ParrotCapture::lifecycle();
        let parrot_enabled_flag = Arc::new(AtomicBool::new(settings.parrot_enabled));
        control.configure_parrot_lifecycle(
            parrot_requests,
            parrot_acknowledgements,
            parrot_enabled_flag.clone(),
        );
        let parrot_capture = if settings.parrot_enabled {
            let (capture, capture_control) = parrot::ParrotCapture::new();
            control.parrot = Some(capture_control);
            Some(capture)
        } else {
            None
        };
        let ctcss_enabled = !settings.ctcss_encode_on_input;
        control.parrot_enabled = settings.parrot_enabled;
        let working_tone =
            prepare_working_tone(settings.activity_indicator, crate::audio::ToneSequence::new);
        Ok((
            Self {
                configuration_inhibit: None,
                transmit_peak: crate::audio::PeakGuard::new(crate::NATIVE_SAMPLE_RATE_HZ),
                transmit_class: TransmitClass::Programme,
                settings,
                remote_non_fm: false,
                remote_unqualified_open: false,
                nonlocal_source_activity: false,
                peer_interrupt_at: None,
                duplex: DuplexPolicy::default(),
                identifiers,
                ids,
                rules,
                satisfied,
                first_due,
                id_speech_deadline: u64::MAX,
                working_tone,
                working_since: None,
                working_timed_out: false,
                telemetry,
                telemetry_switches: Vec::new(),
                courtesy: CourtesyPlanner::new(courtesy),
                announcements: announcements
                    .into_iter()
                    .map(|announcement| AnnouncementState {
                        announcement,
                        enabled: true,
                        satisfied: 0,
                        retry_after: 0,
                        release_pending: false,
                    })
                    .collect(),
                timeout: TimeoutPolicy::default(),
                timeout_media: None,
                tails: TailPlanner::default(),
                activity: ActivitySnapshot::new(),
                now: 0,
                receiver: false,
                receive_gate_epoch: 0,
                linked: false,
                receiver_key: 0,
                receiver_unkey: 0,
                local_receive_release: None,
                last_activity: 0,
                key_idle: 0,
                keyed: false,
                traffic_keyed: false,
                traffic_holding: false,
                transmit_inhibited: false,
                exempt_release: false,
                last_audio: 0,
                release_hang: 0,
                ctcss_hang_until: 0,
                ctcss_enabled,
                release_pending: false,
                suppress_release: false,
                voice_capture,
                private_rf_receiving: false,
                parrot_capture,
                parrot_media_epoch: 0,
                parrot_lifecycle,
                parrot_enabled_flag,
                parrot_pending_ack: None,
            },
            control,
        ))
    }

    /// Install an optional phone courtesy before publishing the station to audio.
    pub(crate) fn set_phone_courtesy(&mut self, media: PreparedMedia) {
        self.courtesy.set_phone(media);
    }

    /// Suppress lower-priority courtesy tones for a named silent link assignment.
    pub(crate) fn set_silent_courtesy_peer(&mut self, peer: String) {
        self.courtesy.set_silent_peer(peer);
    }

    /// Apply one prepared default to release sources with no named assignment.
    pub(crate) fn set_default_courtesy(
        &mut self,
        media: PreparedMedia,
        receiver: bool,
        link: bool,
        phone: bool,
    ) {
        self.courtesy.set_default(media, receiver, link, phone);
    }

    /// Install an optional WebRTC courtesy before publishing the station to audio.
    pub(crate) fn set_webrtc_courtesy(&mut self, media: PreparedMedia) {
        self.courtesy.set_webrtc(media);
    }

    /// Schedule this session's admitted release or cancel its pending cue.
    pub(crate) fn update_webrtc_courtesy(&mut self, session: uuid::Uuid, released: bool) {
        let due = self
            .now
            .saturating_add(samples(self.settings.courtesy_delay_ms));
        self.courtesy
            .webrtc_edge(session, released, self.now, due, &mut self.telemetry.trace);
    }

    /// Schedule an admitted caller's release or cancel its own pending cue on rekey.
    pub(crate) fn phone_voice_edge(&mut self, ingress: u64, keyed: bool) {
        let due = self
            .now
            .saturating_add(samples(self.settings.courtesy_delay_ms));
        self.courtesy
            .phone_edge(ingress, keyed, self.now, due, &mut self.telemetry.trace);
    }

    /// Tail media is installed only during control-side construction, before publication.
    pub(crate) fn set_tails(&mut self, tails: Vec<Tail>) -> Result<(), ControllerError> {
        self.tails = TailPlanner::new(tails)?;
        Ok(())
    }

    pub(crate) fn bind_automatic_telemetry(
        &mut self,
        control: &mut ControllerControl,
        binding: ResourceBinding,
        key: &str,
        source: Option<AutomaticTelemetrySource>,
        enabled: bool,
    ) {
        let requested = control.register_automatic_telemetry(binding, key, enabled);
        if let Some(source) = source {
            self.telemetry_switches.push(TelemetrySwitch {
                source,
                requested,
                applied: true,
            });
        }
    }

    fn sync_automatic_telemetry(&mut self) {
        for position in 0..self.telemetry_switches.len() {
            let switch = &mut self.telemetry_switches[position];
            let enabled = switch.requested.load(Ordering::Acquire);
            if switch.applied == enabled {
                continue;
            }
            switch.applied = enabled;
            let source = match switch.source {
                AutomaticTelemetrySource::Identifier(index) => {
                    self.identifiers.set_enabled(index, enabled);
                    Source::Identifier(index)
                }
                AutomaticTelemetrySource::Announcement(index) => {
                    let announcement = &mut self.announcements[index];
                    announcement.enabled = enabled;
                    announcement.release_pending = false;
                    Source::Announcement(index)
                }
                AutomaticTelemetrySource::Tail(index) => {
                    self.tails.items[index].enabled = enabled;
                    if !enabled {
                        self.tails.complete(index, self.now, false);
                    }
                    Source::Tail(index)
                }
            };
            if !enabled {
                if self.telemetry.active == Some(source) {
                    self.telemetry.active = None;
                }
                let ticket = self.media(Some(source)).and_then(|media| {
                    media.0.cancel();
                    media.9.take()
                });
                if let Some(ticket) = ticket {
                    self.telemetry.trace.record(
                        ticket,
                        self.now,
                        TelemetryPhase::Cancelled,
                        Some("cancelled"),
                    );
                }
            }
        }
    }

    /// Clone the atomic receive-only activity handle outside audio processing.
    #[must_use]
    pub fn activity(&self) -> ActivitySnapshot {
        self.activity.clone()
    }

    /// Feed the already mixed receive tap to the preallocated parrot capture owner.
    pub fn observe_parrot(&mut self, active: bool, samples: &[f32]) {
        self.observe_parrot_at_epoch(active, samples, self.parrot_media_epoch, false);
    }

    /// Whether the station's parrot is dedicated to local simplex playback.
    pub(crate) fn local_parrot_only(&self) -> bool {
        self.settings.parrot_unlinked_only
    }

    /// Cut parrot capture and playback at station isolation boundaries with no PCM handoff.
    pub(crate) fn observe_parrot_at_epoch(
        &mut self,
        active: bool,
        samples: &[f32],
        media_epoch: u64,
        external_connection: bool,
    ) {
        self.sync_parrot_lifecycle();
        let suspended = media_epoch & 1 != 0 || (self.local_parrot_only() && external_connection);
        let mut epoch = self.telemetry.parrot_epoch.load(Ordering::Relaxed);
        let changed = self.parrot_media_epoch != media_epoch || (epoch & 1 != 0) != suspended;
        if changed {
            self.parrot_media_epoch = media_epoch;
            epoch = (epoch & !1).wrapping_add(2) | u64::from(suspended);
            self.telemetry.parrot_epoch.store(epoch, Ordering::Release);
        }
        if changed || suspended {
            self.telemetry.disable_parrot(self.now);
        }
        if let Some(capture) = &mut self.parrot_capture {
            if changed || suspended {
                capture.discard(active);
            } else {
                capture.observe_at_epoch(active, samples, epoch);
            }
        }
    }

    /// Whether a parrot segment currently owns the transmitter media slot.
    #[cfg(test)]
    pub(crate) fn parrot_playback_active(&self) -> bool {
        self.telemetry.active == Some(Source::Parrot)
    }

    /// Cancel only the resumed direct peer's pending courtesy; active playback continues.
    pub fn link_keyed(&mut self, direct: &str) {
        if !direct.is_empty() {
            self.courtesy
                .cancel(direct, self.now, &mut self.telemetry.trace);
        }
    }

    /// A kerchunk cannot retain traffic hang; normal releases clear prior suppression.
    fn receive_unkeyed(&mut self, kerchunk: bool) {
        self.timeout.unkey(self.now);
        self.suppress_release = kerchunk;
        if kerchunk {
            self.duplex = DuplexPolicy::default();
            self.release_hang = 0;
        }
    }

    /// Apply a direct-peer unkey on the audio owner, selecting advisory/direct/generic media.
    pub fn link_unkeyed(&mut self, direct: &str, selected: &str, kerchunk: bool) {
        self.receive_unkeyed(kerchunk);
        if !kerchunk && !direct.is_empty() {
            self.courtesy.schedule(
                direct,
                selected,
                self.now,
                self.now
                    .saturating_add(samples(self.settings.courtesy_delay_ms)),
                &mut self.telemetry.trace,
            );
        }
    }

    /// Apply configured receive admission before reporting activity or routing local audio.
    /// The provider and digit detector own their raw input observations.
    pub fn admits_local_receive(&self, qualified: bool) -> bool {
        let qualified = qualified && !self.settings.receive_disabled;
        self.telemetry
            .rx_qualified
            .store(qualified, Ordering::Release);
        qualified && self.receive_epoch() & 1 == 0
    }
    /// An active keypad voice session consumes only qualified local PCM before all mix routing.
    pub(crate) fn public_qualified_rx(&mut self, qualified: bool, pcm: &[f32]) -> bool {
        let qualified = self.admits_local_receive(qualified);
        let private = self.voice_capture.suppress_public_rx(qualified, pcm);
        self.private_rf_receiving = private && qualified;
        qualified && !private
    }

    /// Epoch of the actual local operational receive gate.
    pub fn receive_epoch(&self) -> u64 {
        self.telemetry.rx_muted.load(Ordering::Acquire)
    }

    fn sync_receive_gate(&mut self) {
        let epoch = self.receive_epoch();
        if self.receive_gate_epoch != epoch {
            self.receive_gate_epoch = epoch;
            // Reset receive history when mute changes to avoid inventing an unkey.
            self.receiver = false;
        }
    }
    /// Apply a sample-free receive edge without advancing playback or elapsed time.
    pub fn process_event(&mut self, receiving: bool, linked: bool) -> bool {
        let receiving = self.admits_local_receive(receiving);
        self.process_event_with_activity(receiving, linked, receiving || linked)
    }

    /// Whether the current native output tick should transmit the configured CTCSS tone.
    ///
    /// Disabled activity scoping preserves the radio's existing tone behavior.
    #[must_use]
    pub fn ctcss_enabled(&self) -> bool {
        !self.settings.transmit_disabled && self.ctcss_enabled
    }

    /// Take the most recent local unkey decision on the serial transmit owner.
    pub fn take_local_receive_release(&mut self) -> Option<LocalReceiveRelease> {
        self.local_receive_release.take()
    }

    /// Observe the policy already applied by this serial transmit owner.
    pub fn transmit_policy_status(&self) -> TransmitPolicyStatus {
        TransmitPolicyStatus {
            inhibited: self.transmit_inhibited,
            timed_out: self.timeout.blocked(),
            traffic_holding: self.traffic_holding,
        }
    }

    fn process_event_with_activity(
        &mut self,
        receiving: bool,
        linked: bool,
        source_activity: bool,
    ) -> bool {
        self.sync_receive_gate();
        self.sync_parrot_lifecycle();
        self.apply_parrot_disable();
        self.sync_automatic_telemetry();
        self.activity.set_active(source_activity);
        self.step(receiving, linked, source_activity, None, 0.0, None);
        self.publish_media_activity(false);
        self.keyed
    }

    /// Replace local receive PCM with transmit PCM; return final requested PTT.
    ///
    /// Linked PCM may be shorter than the output; missing samples are silence. Each sample
    /// advances exactly one 48-kHz tick. Peak protection processes the completed audio block.
    /// The caller supplies finite normalized PCM and applies the returned PTT to its adapter.
    pub fn process_audio(
        &mut self,
        receiving: bool,
        linked: bool,
        link_audio: &[f32],
        audio: &mut [f32],
    ) -> bool {
        let receiving = self.admits_local_receive(receiving);
        self.process_audio_outputs(
            receiving,
            linked,
            receiving || linked,
            link_audio,
            audio,
            None,
        )
    }

    /// Render RF, parrot fanout, and addressed replies into separate preallocated outputs.
    pub(crate) fn process_audio_with_parrot(
        &mut self,
        receiving: bool,
        linked: bool,
        source_activity: bool,
        link_audio: &[f32],
        audio: &mut [f32],
        parrot: ParrotOutput<'_>,
    ) -> bool {
        self.process_audio_outputs(
            receiving,
            linked,
            source_activity,
            link_audio,
            audio,
            Some(parrot),
        )
    }

    fn process_audio_outputs(
        &mut self,
        receiving: bool,
        linked: bool,
        source_activity: bool,
        link_audio: &[f32],
        audio: &mut [f32],
        mut parrot_output: Option<ParrotOutput<'_>>,
    ) -> bool {
        self.sync_parrot_lifecycle();
        self.apply_parrot_disable();
        self.sync_automatic_telemetry();
        if let Some(output) = &mut parrot_output {
            *output.active = false;
        }
        if audio.is_empty() {
            return self.process_event_with_activity(receiving, linked, source_activity);
        }
        if parrot_output.as_ref().is_some_and(|output| {
            output.samples.len() != audio.len()
                || output
                    .regeneration
                    .is_some_and(|samples| samples.len() != audio.len())
        }) {
            return self.process_event_with_activity(receiving, linked, source_activity);
        }
        self.sync_receive_gate();
        self.activity.set_active(source_activity);
        if let Some(output) = &mut parrot_output {
            output.samples.fill(0.0);
        }
        let mut branches = parrot_output
            .as_mut()
            .and_then(|output| output.branches.take())
            .filter(|branch| branch.matches_transmit_len(audio.len()));
        if let Some(branches) = &mut branches {
            *branches.preserve_timing = false;
        }
        let mut segment_start = 0;
        for offset in 0..audio.len() {
            let observed = branches.as_mut().map(|branch| TransmitBranchSample {
                voice: &mut branch.voice[offset],
                public_telemetry_input: &mut branch.public_telemetry_input[offset],
                public_telemetry: &mut branch.public_telemetry[offset],
                incoming_text: &mut branch.incoming_text[offset],
                regeneration: &mut branch.regeneration[offset],
            });
            let parrot_sample = parrot_output.as_mut().map(|output| ProgramSample {
                branches: observed,
                parrot: &mut output.samples[offset],
                parrot_active: &mut *output.active,
                reply: output
                    .replies
                    .as_deref_mut()
                    .and_then(|replies| replies.get_mut(offset)),
                regeneration: output.regeneration.and_then(|samples| samples[offset]),
                local_media: output.local_media.active.then(|| {
                    output
                        .local_media
                        .samples
                        .get(offset)
                        .copied()
                        .unwrap_or(0.0)
                }),
            });
            let (rf, class, preserve_timing) = self.step(
                receiving,
                linked,
                source_activity,
                Some(&audio[offset..]),
                link_audio.get(offset).copied().unwrap_or(0.0),
                parrot_sample,
            );
            if let Some(branches) = &mut branches {
                *branches.preserve_timing |= preserve_timing;
            }
            if class != self.transmit_class {
                self.transmit_peak.apply(&mut audio[segment_start..offset]);
                // Priority notices and signaling have their own calibrated level.
                self.transmit_peak.reset();
                self.transmit_class = class;
                segment_start = offset;
            }
            audio[offset] = rf;
            self.now = self.now.saturating_add(1);
        }
        self.transmit_peak.apply(&mut audio[segment_start..]);
        self.publish_media_activity(parrot_output.is_some_and(|output| output.local_media.active));
        self.activity.advance_clock(self.now);
        self.keyed
    }

    fn publish_media_activity(&self, local_media: bool) {
        self.activity.set_media_busy(
            local_media
                || self.keyed
                || self.telemetry.active.is_some()
                || self.telemetry.status_pending()
                || self.telemetry.parrot_pending()
                || self.courtesy.pending()
                || self.tails.pending()
                || self.release_pending,
        );
    }

    fn sync_parrot_lifecycle(&mut self) {
        if let Some(acknowledgement) = self.parrot_pending_ack.take() {
            if let Err(rtrb::PushError::Full(acknowledgement)) =
                self.parrot_lifecycle.acknowledgements.push(acknowledgement)
            {
                self.parrot_pending_ack = Some(acknowledgement);
                return;
            }
        }
        let acknowledgement = match self.parrot_lifecycle.requests.pop() {
            Ok(ParrotRequest::Enable(capture)) => {
                self.parrot_capture = Some(capture);
                ParrotAck::Enabled
            }
            Ok(ParrotRequest::Disable) => {
                self.telemetry.disable_parrot(self.now);
                let capture = self
                    .parrot_capture
                    .take()
                    .expect("disable requests follow an acknowledged enable");
                ParrotAck::Disabled(capture)
            }
            Err(_) => return,
        };
        if let Err(rtrb::PushError::Full(acknowledgement)) =
            self.parrot_lifecycle.acknowledgements.push(acknowledgement)
        {
            self.parrot_pending_ack = Some(acknowledgement);
        }
    }

    fn apply_parrot_disable(&mut self) {
        if !self.parrot_enabled_flag.load(Ordering::Acquire) {
            self.telemetry.disable_parrot(self.now);
        }
    }

    fn id_ready(&self, selected: usize, busy: bool) -> bool {
        self.ids.get(selected).is_some_and(|id| {
            let Some(maximum) = id.polite_maximum_wait_ms.filter(|_| busy) else {
                return true;
            };
            let due = self.identifier_due(selected, id);
            self.now.saturating_sub(due) >= samples(maximum)
        })
    }

    fn identifier_due(&self, index: usize, id: &Identifier) -> u64 {
        if id.first_key_only {
            self.first_due.get(index).copied().unwrap_or(self.now)
        } else {
            self.satisfied
                .get(index)
                .copied()
                .unwrap_or(self.now)
                .saturating_add(samples(id.interval_ms))
        }
    }

    fn queue_identifier_observation(&mut self, index: usize) {
        let id = &self.ids[index];
        if id.media.9.is_none() {
            let deadline_sample = id.polite_maximum_wait_ms.map(|limit| {
                self.identifier_due(index, id)
                    .saturating_add(samples(limit))
            });
            self.ids[index].media.9 = Some(self.telemetry.trace.queue(
                self.now,
                "id",
                "local",
                deadline_sample,
            ));
        }
    }

    fn select_identifier(
        &self,
        receiving: bool,
        busy: bool,
        after_hang: bool,
    ) -> (Option<usize>, Option<usize>) {
        let expired = |index: usize| {
            self.ids[index].polite_maximum_wait_ms.is_some() && self.id_ready(index, true)
        };
        let selected = self.identifiers.select(
            &self.rules,
            self.now,
            receiving,
            self.transmits_during_receive(),
        );
        let minimum_priority = selected
            .filter(|&index| {
                self.ids[index].first_key_only && self.ids[index].polite_maximum_wait_ms.is_some()
            })
            .map_or(i32::MIN, |index| self.ids[index].priority);
        let eligible = selected
            .filter(|&index| expired(index) || (after_hang && self.id_ready(index, busy)))
            .or_else(|| {
                // A polite initial covers lower-priority IDs; their deadlines cannot bypass it.
                // Periodic IDs retain their hard-deadline arbitration.
                self.identifiers.select_where(
                    &self.rules,
                    self.now,
                    receiving,
                    self.transmits_during_receive(),
                    |index| expired(index) && self.ids[index].priority >= minimum_priority,
                )
            });
        (selected, eligible)
    }

    /// Borrow the generation-owned envelope without moving or reclaiming it on audio.
    fn media(&mut self, source: Option<Source>) -> Option<&mut PreparedMedia> {
        self.media_with_trace(source).map(|(media, _)| media)
    }

    fn media_with_trace(
        &mut self,
        source: Option<Source>,
    ) -> Option<(&mut PreparedMedia, &mut observation::Trace)> {
        let media = match source? {
            Source::Status => self.telemetry.status.as_mut(),
            Source::Parrot => self.telemetry.parrot.as_mut(),
            Source::Courtesy(index) => self.courtesy.media.get_mut(index),
            Source::Identifier(index) => self.ids.get_mut(index).map(|id| &mut id.media),
            Source::Announcement(index) => self
                .announcements
                .get_mut(index)
                .map(|a| &mut a.announcement.media),
            Source::Tail(index) => self
                .tails
                .items
                .get_mut(index)
                .map(|item| &mut item.tail.media),
        }?;
        Some((media, &mut self.telemetry.trace))
    }

    /// Satisfy the selected ID and lower priorities through the existing timing policy.
    fn satisfy_identifier(&mut self, index: usize) {
        self.identifiers.complete(&self.rules, index, self.now);
        let priority = self.ids[index].priority;
        for (i, (id, satisfied)) in self.ids.iter_mut().zip(&mut self.satisfied).enumerate() {
            if i == index || (self.identifiers.enabled(i) && id.priority < priority) {
                *satisfied = self.now;
                id.media.observe_completion(
                    &mut self.telemetry.trace,
                    self.now,
                    TelemetryPhase::Cancelled,
                    Some("identifier_satisfied"),
                );
            }
        }
    }

    /// Finish exactly one attempt; cancellation never advances successful cooldowns.
    fn complete_playback(&mut self, source: Option<Source>, outcome: PlaybackOutcome) {
        if let Some(ticket) = self.media(source).and_then(|media| media.9.take()) {
            let (phase, reason) = match outcome {
                PlaybackOutcome::Succeeded => (TelemetryPhase::Finished, None),
                PlaybackOutcome::Cancelled => (TelemetryPhase::Cancelled, Some("cancelled")),
                PlaybackOutcome::Failed | PlaybackOutcome::Active => {
                    (TelemetryPhase::Failed, Some("media_source"))
                }
            };
            self.telemetry.trace.record(ticket, self.now, phase, reason);
        }
        match source {
            Some(Source::Identifier(index)) if outcome == PlaybackOutcome::Succeeded => {
                self.satisfy_identifier(index);
            }
            Some(Source::Announcement(index)) if outcome == PlaybackOutcome::Succeeded => {
                self.announcements[index].satisfied = self.now;
            }
            Some(Source::Identifier(index)) => {
                self.identifiers.defer(&self.rules, index, self.now);
            }
            Some(Source::Announcement(index)) => {
                let a = &mut self.announcements[index];
                a.retry_after = self.now.saturating_add(samples(a.announcement.interval_ms));
            }
            Some(Source::Status) => {
                if outcome == PlaybackOutcome::Succeeded {
                    if let Some(recipe) = self.telemetry.status.as_ref().and_then(|media| media.8) {
                        if let Some(index) =
                            self.ids.iter().position(|id| id.media.8 == Some(recipe))
                        {
                            self.ids[index].media.0.cancel();
                            self.satisfy_identifier(index);
                        }
                        if let Some(index) = self
                            .tails
                            .items
                            .iter()
                            .position(|tail| tail.tail.media.8 == Some(recipe))
                        {
                            let tail = &mut self.tails.items[index].tail.media;
                            tail.0.cancel();
                            tail.observe_completion(
                                &mut self.telemetry.trace,
                                self.now,
                                TelemetryPhase::Cancelled,
                                Some("alternate_delivery"),
                            );
                            self.tails.complete(index, self.now, true);
                        }
                    }
                }
                self.telemetry.finish_status();
            }
            Some(Source::Parrot) => self.telemetry.finish_parrot(),
            Some(Source::Tail(index)) => {
                self.tails
                    .complete(index, self.now, outcome == PlaybackOutcome::Succeeded);
            }
            _ => {}
        }
    }

    fn working_sample(&mut self, waiting: bool) -> Option<f32> {
        if !waiting || self.settings.activity_indicator.mode != ActivityIndicatorMode::Tone {
            self.working_since = None;
            return None;
        }
        let since = *self.working_since.get_or_insert(self.now);
        let elapsed = self.now.saturating_sub(since);
        let interval = samples(self.settings.activity_indicator.interval_ms);
        if elapsed < interval {
            return None;
        }
        self.working_tone
            .get((elapsed % interval) as usize)
            .copied()
    }

    fn step(
        &mut self,
        receiving: bool,
        linked: bool,
        source_activity: bool,
        input: Option<&[f32]>,
        link_sample: f32,
        parrot_output: Option<ProgramSample<'_>>,
    ) -> (f32, TransmitClass, bool) {
        let local_media = parrot_output.as_ref().and_then(|output| output.local_media);
        if self.telemetry.cancel_message.swap(false, Ordering::AcqRel) {
            let source = self
                .telemetry
                .active
                .take()
                .or(self.telemetry.held_status.then_some(Source::Status));
            if let Some(media) = self.media(source) {
                media.0.cancel();
                self.complete_playback(source, PlaybackOutcome::Cancelled);
            }
        }
        self.telemetry.poll_status(self.now);
        let receive = receiving || linked;
        let unqualified_local = self.remote_non_fm && self.remote_unqualified_open;
        let status_idle = !linked
            && !self.private_rf_receiving
            && !self.nonlocal_source_activity
            && (unqualified_local || !receive && !source_activity)
            && local_media.is_none()
            && self
                .telemetry
                .peer_status()
                .is_none_or(|peer| !peer.active());
        let active_status =
            !self.timeout.blocked() && self.telemetry.active == Some(Source::Status);
        if let Some(media) = self.telemetry.status.as_mut().filter(|media| {
            !status_idle && active_status && !media.0.has_output() && !media.force_morse()
        }) {
            // Retain the message, but release its producer and playback slot.
            // A new attempt after unkey must not block an identifier deadline.
            media.0.restart(false);
            media.0.defer(false);
            self.telemetry.active = None;
            self.telemetry.held_status = true;
        }
        let idle = self.now.saturating_sub(self.last_activity);
        // Include every qualified peer, even when group priority selects another for TX.
        if receive || source_activity {
            self.activity.publish(self.now);
        }
        if receive {
            self.ctcss_hang_until = self
                .now
                .saturating_add(1)
                .saturating_add(samples(self.settings.ctcss_hang_ms));
            if !self.receiver && !self.linked {
                self.key_idle = idle;
                self.suppress_release = false;
            }
            self.last_activity = self.now;
            self.identifiers.activity();
        }
        if receiving && !self.receiver {
            self.receiver_key = self.now;
            self.courtesy
                .cancel("", self.now, &mut self.telemetry.trace);
        }
        if !receiving && self.receiver {
            self.receiver_unkey = self.now;
            let duration_samples = self.now.saturating_sub(self.receiver_key);
            let kerchunk = self.settings.kerchunk_max_ms != 0
                && duration_samples <= samples(self.settings.kerchunk_max_ms);
            self.local_receive_release = Some(LocalReceiveRelease {
                duration_samples,
                kerchunk,
            });
            self.receive_unkeyed(kerchunk);
            if !kerchunk {
                self.courtesy.schedule(
                    "",
                    "",
                    self.now,
                    self.now
                        .saturating_add(samples(self.settings.courtesy_delay_ms)),
                    &mut self.telemetry.trace,
                );
            }
        }
        if self.suppress_release && !receive && (self.receiver || self.linked) {
            // Clear only the final suppressed release, not other ongoing traffic's opportunity.
            self.courtesy
                .cancel_waiting(self.now, &mut self.telemetry.trace, "release_suppressed");
            for announcement in &mut self.announcements {
                if announcement.announcement.interval_ms == 0 {
                    announcement.release_pending = false;
                }
            }
        }
        self.tails.observe(
            receive || source_activity,
            self.now,
            samples(self.settings.hang_ms),
            self.suppress_release,
            !self.timeout.blocked(),
            &mut self.telemetry.trace,
        );
        if let Some(Source::Tail(index)) = self.telemetry.active {
            if !self.tails.items[index].started && !self.tails.pending() {
                self.telemetry.active = None;
            }
        }
        self.receiver = receiving;
        self.linked = linked;
        if source_activity && self.telemetry.parrot_pending() {
            self.telemetry.discard_pending_parrot(self.now);
        }
        let inhibited = self.settings.transmit_disabled
            || self.telemetry.site_inhibit.load(Ordering::Acquire)
            || self
                .configuration_inhibit
                .as_ref()
                .is_some_and(|gate| gate.load(Ordering::Acquire));
        self.transmit_inhibited = inhibited;
        self.traffic_holding = false;
        if self.timeout.blocked() {
            self.working_since = None;
            let notice =
                self.timeout_sample(receive || source_activity, inhibited, input, parrot_output);
            return (notice, TransmitClass::Timeout, !inhibited);
        }
        let may_transmit = !inhibited && (self.transmits_during_receive() || !receiving);
        let courtesy_ready = !receive && self.courtesy.ready(self.now);
        let since_unkey = self.now.saturating_sub(self.receiver_unkey);
        let command_due = !receiving && since_unkey >= samples(self.settings.courtesy_delay_ms);
        let status_due = since_unkey >= samples(250);
        let primary_ready = |queue: &TelemetryPlanner| {
            if queue.command_response() {
                command_due
            } else {
                status_due
            }
        };
        self.telemetry.expire_status(
            self.now,
            may_transmit,
            courtesy_ready,
            status_idle && primary_ready(&self.telemetry),
            receiving.then_some(self.receiver_key),
            linked
                || self.private_rf_receiving
                || self.nonlocal_source_activity
                || (source_activity && !receiving),
        );
        self.telemetry.poll_status(self.now);
        if may_transmit
            && courtesy_ready
            && self.telemetry.active == Some(Source::Status)
            && self
                .telemetry
                .status
                .as_ref()
                .is_some_and(|m| !m.0.has_output())
        {
            // Yield the slot before first PCM. Keep the status attempt and its original deadline.
            self.telemetry.active = None;
            self.telemetry.held_status = true;
        }
        let active_before = self.telemetry.active;
        let peer_before = active_before == Some(Source::Status)
            && self
                .telemetry
                .status
                .as_ref()
                .is_some_and(PreparedMedia::private_reply);
        if receive
            || (!peer_before && matches!(active_before, Some(Source::Status | Source::Courtesy(_))))
        {
            self.release_pending = false;
        }
        let announcement_due = self.announcements.iter().position(|a| a.due(self.now));
        let ordinary = receive
            || (!peer_before
                && matches!(
                    active_before,
                    Some(Source::Status | Source::Courtesy(_) | Source::Identifier(_))
                ));
        let release_expired = self.keyed
            && !ordinary
            && active_before.is_none()
            && self.now.saturating_sub(self.last_audio) >= self.release_hang;
        if let Some(index) = announcement_due {
            if release_expired
                || (!self.keyed
                    && !receive
                    && self
                        .announcements
                        .get(index)
                        .is_some_and(|a| a.announcement.interval_ms != 0))
            {
                self.release_pending = true;
            }
        }
        let pending_status =
            self.telemetry.status_pending() && self.telemetry.peer_status().is_none();
        let peer_ready = self
            .telemetry
            .peer_status()
            .is_some_and(|peer| !peer.active());
        // Expiry can retire the previous head. Use the current reply's delay even for Morse.
        let status_ready = (self.telemetry.status_morse()
            && (!self.telemetry.command_response() || command_due))
            || (status_idle && (peer_ready || (primary_ready(&self.telemetry) && pending_status)));
        let parrot_ready = !source_activity && self.telemetry.parrot_pending();
        if (may_transmit || peer_ready) && self.telemetry.active.is_none() {
            if courtesy_ready {
                self.telemetry.active = self.courtesy.pop().and_then(|index| {
                    self.courtesy.media.get_mut(index).map(|media| {
                        media.0.restart(false);
                        Source::Courtesy(index)
                    })
                });
            } else if status_ready {
                self.telemetry.start_status(self.now);
            } else if parrot_ready {
                self.telemetry.start_parrot(self.now);
            }
        }
        let peer_status = self.telemetry.active == Some(Source::Status)
            && self
                .telemetry
                .status
                .as_ref()
                .is_some_and(PreparedMedia::private_reply);
        let peers_only = self.telemetry.active == Some(Source::Status)
            && self
                .telemetry
                .status
                .as_ref()
                .and_then(|m| m.7)
                .is_some_and(|p| p.destination == PlaybackDestination::Peers);
        let local_telemetry = self.telemetry.active.is_some() && !peer_status && !peers_only;
        let busy = receive
            || source_activity
            || pending_status
            || parrot_ready
            || self.courtesy.pending()
            || self.telemetry.active.is_some()
            || self.tails.pending()
            || self.tails.hanging(self.now);
        let after_hang =
            announcement_due.is_none() || !self.keyed || release_expired || self.release_pending;
        let (candidate, mut selected) = self.select_identifier(receiving, busy, after_hang);
        if let Some(candidate) = candidate {
            self.queue_identifier_observation(candidate);
        }
        let mut ready = selected.is_some();
        let active_stream = self
            .media(active_before)
            .is_some_and(|media| media.0.is_streaming());
        let selected_stream = selected
            .and_then(|index| self.ids.get(index))
            .is_some_and(|id| id.media.0.is_streaming());
        let regeneration = parrot_output
            .as_ref()
            .and_then(|output| output.regeneration);
        let demand = local_media.is_some() || regeneration.is_some() || linked
            || (self.repeats_local() && receiving)
            || (local_telemetry && !active_stream)
            || self.courtesy.pending()
            || parrot_ready
            // A ready status has already become active above when transmission is allowed.
            || (input.is_some() && ready && !selected_stream)
            || (self.release_pending && announcement_due.is_some());
        if may_transmit && demand && !self.keyed {
            let key_idle = self.key_idle.max(idle);
            if let Some(index) = self.identifiers.first_key(&self.rules, key_idle, self.now) {
                self.first_due[index] = self.now;
            }
            self.key_idle = 0;
            let (candidate, eligible) = self.select_identifier(receiving, busy, after_hang);
            if let Some(candidate) = candidate {
                self.queue_identifier_observation(candidate);
            }
            selected = eligible;
            ready = selected.is_some();
        }
        if may_transmit && ready && input.is_some() {
            if let Some(Source::Tail(index)) = self.telemetry.active {
                let item = &mut self.tails.items[index];
                if item.started {
                    item.tail.media.0.rewind();
                    item.suspended = true;
                } else {
                    item.tail.media.0.cancel();
                }
                self.telemetry.active = None;
            }
        }
        if input.is_some() && may_transmit && self.telemetry.active.is_none() {
            if let Some(index) = selected {
                self.queue_identifier_observation(index);
                self.ids[index].media.0.restart(receive);
                self.id_speech_deadline = self.now.saturating_add(samples(ID_SPEECH_WAIT_MS));
                self.telemetry.active = Some(Source::Identifier(index));
            } else if let Some(index) = self.tails.ready(self.now) {
                let item = &mut self.tails.items[index];
                if !item.suspended {
                    // A fresh tail is ready only after all traffic has released.
                    item.tail.media.0.restart(false);
                }
                item.suspended = false;
                self.telemetry.active = Some(Source::Tail(index));
            } else if self.release_pending && !pending_status && !self.courtesy.pending() {
                self.telemetry.active = announcement_due.and_then(|index| {
                    self.announcements.get_mut(index).map(|a| {
                        a.release_pending = false;
                        a.announcement.media.observe_queue(
                            &mut self.telemetry.trace,
                            self.now,
                            "announcement",
                        );
                        a.announcement.media.0.restart(false);
                        Source::Announcement(index)
                    })
                });
            }
        }
        // Preserve a spoken message across a kerchunk. Receiver and link bursts
        // qualify independently, so overlapping short keys cannot add together.
        let limit = samples(self.settings.kerchunk_max_ms);
        let local_interrupt = receiving && self.now.saturating_sub(self.receiver_key) >= limit;
        if !self.nonlocal_source_activity {
            // Standalone renderers supply an aggregate input without a link mixer.
            if linked || (source_activity && !receiving) {
                self.peer_interrupt_at
                    .get_or_insert_with(|| self.now.saturating_add(limit));
            } else {
                self.peer_interrupt_at = None;
            }
        }
        let peer_interrupt = self.peer_interrupt_at.is_some_and(|at| self.now >= at);
        let rendered_source = self.telemetry.active;
        let policy = self.media(rendered_source).and_then(|media| media.7);
        let exempt = matches!(rendered_source, Some(Source::Tail(_)))
            || (rendered_source == Some(Source::Status) && policy.is_some());
        let reply_target = if peer_status {
            self.telemetry
                .peer_status()
                .map(|peer| (peer.identity(), peer.active()))
        } else {
            None
        };
        self.ctcss_enabled = if !self.settings.ctcss_encode_on_input {
            true
        } else {
            match rendered_source {
                Some(Source::Status) if !peer_status => true,
                Some(_) => false,
                None => pending_status || receive || self.now < self.ctcss_hang_until,
            }
        };
        let ordinary_playback_allowed = self.timeout.allows_playback(
            self.traffic_keyed,
            self.now,
            samples(self.settings.transmit_timeout_ms),
        );
        let local_playback_allowed = may_transmit && (exempt || ordinary_playback_allowed);
        let force_morse = rendered_source == Some(Source::Status)
            && (self.telemetry.status_morse()
                || (status_idle
                    && local_playback_allowed
                    && input.is_some()
                    && self.telemetry.terminal_link_morse(self.now)))
            || matches!(rendered_source, Some(Source::Identifier(index))
                if self.now >= self.id_speech_deadline && !self.ids[index].media.0.has_output());
        let now = self.now;
        let mut telemetry_sample = [0.0];
        let mut made = 0;
        let mut continuing_media = false;
        let mut outcome = None;
        if let Some((media, trace)) = self.media_with_trace(rendered_source) {
            let playback = &mut media.0;
            let first_output = !playback.has_output();
            let interrupt = force_morse
                || ((local_interrupt || peer_interrupt || (local_media.is_some() && !peer_status))
                    && matches!(
                        rendered_source,
                        Some(
                            Source::Identifier(_)
                                | Source::Announcement(_)
                                | Source::Tail(_)
                                | Source::Status
                        )
                    ))
                || (source_activity && rendered_source == Some(Source::Parrot));
            if (if peer_status {
                peer_ready
            } else {
                local_playback_allowed
            }) && let Some(block) = input
            {
                // Operator messages can carry per-sample cancellation and read receipts.
                let window = match rendered_source {
                    Some(Source::Status) => 1,
                    _ => block.len(),
                };
                made = playback.render_window(interrupt, &mut telemetry_sample, window);
            } else {
                playback.defer(interrupt);
            }
            // Preparation alone does not key. Once audible, a composition owns
            // PTT through pending segment boundaries until completion or failure.
            continuing_media = playback.has_output() && !playback.is_finished();
            outcome = playback.is_finished().then(|| playback.outcome());
            if first_output && made != 0 {
                let label = media.display_label();
                media.observe_started(trace, now, label);
            }
        }
        if let Some(outcome) = outcome {
            self.telemetry.active = None;
            self.complete_playback(rendered_source, outcome);
        }
        if let Some(Source::Tail(index)) = self.telemetry.active {
            self.tails.items[index].started |= made != 0;
        }
        if !self.announcements.iter().any(|a| a.due(self.now))
            && !matches!(self.telemetry.active, Some(Source::Announcement(_)))
        {
            self.release_pending = false;
        }
        let local_output = !peer_status && !peers_only;
        let telemetry_audio = made != 0 && local_output;
        let message_audio = exempt && (telemetry_audio || (continuing_media && local_output));
        let suppress_repeat = policy.is_some_and(|policy| !policy.repeat_during_playback)
            && (made != 0 || continuing_media);
        let short_tail = matches!(
            rendered_source,
            Some(Source::Identifier(_) | Source::Announcement(_) | Source::Tail(_))
        );
        let operator_work = self.telemetry.operator_work_pending();
        let operator_reply = self.telemetry.status_keys_before_audio(self.now);
        if !operator_work && !operator_reply {
            self.working_timed_out = false;
        }
        let working = self.settings.activity_indicator.mode != ActivityIndicatorMode::Disabled
            && may_transmit
            && status_idle
            && regeneration.is_none()
            && made == 0
            && !continuing_media
            && !self.working_timed_out
            && (operator_work || operator_reply);
        if working {
            // The local command cue uses the same tone signaling as its reply.
            self.ctcss_enabled = true;
        }
        let other = linked || (self.repeats_local() && receiving) || self.courtesy.pending();
        let transmit = local_media.is_some()
            || regeneration.is_some()
            || other
            || working
            || (telemetry_audio && !exempt)
            || (continuing_media && local_output && !exempt);
        let hang = if short_tail && !other {
            2400
        } else {
            samples(self.settings.hang_ms)
        };
        let full_duplex = self.transmits_during_receive();
        let receiver_demand = receiving && !self.remote_non_fm;
        let mut requested =
            self.duplex
                .update(full_duplex, receiver_demand, transmit, self.now, hang);
        let duplex_hang = requested && !transmit && !(full_duplex && receiver_demand);
        let tail_hang = may_transmit && self.traffic_keyed && self.tails.hanging(self.now);
        if tail_hang {
            requested = true;
        }
        if !transmit
            && self.telemetry.active.is_none()
            && self.tails.waiting_for_unkey(self.now)
            && self.now.saturating_sub(self.last_audio) >= self.release_hang.min(2400)
        {
            requested = false;
        }
        if may_transmit && self.traffic_keyed && self.tails.ready(self.now).is_some() && !exempt {
            requested = true;
        }
        self.traffic_keyed = self.timeout.apply(
            requested && !inhibited,
            self.traffic_keyed,
            self.now,
            samples(self.settings.transmit_timeout_ms),
        );
        if self.timeout.blocked() {
            self.working_since = None;
            // An unresolved command must not keep rekeying each time the normal
            // idle timeout notice clears. Eventual playable audio can still run.
            self.working_timed_out |= working;
            self.begin_timeout();
            let notice =
                self.timeout_sample(receive || source_activity, inhibited, input, parrot_output);
            return (notice, TransmitClass::Timeout, !inhibited);
        }
        self.traffic_holding = self.traffic_keyed && !transmit && (duplex_hang || tail_hang);
        if !self.traffic_keyed {
            self.duplex = DuplexPolicy::default();
        }
        // Allowed traffic is keyed above; a blocked timeout has already returned.
        if transmit && may_transmit {
            self.last_audio = self.now;
            self.release_hang = hang;
            self.exempt_release = false;
        }
        if message_audio && may_transmit {
            self.last_audio = self.now;
            self.release_hang = 2400;
            self.exempt_release = !self.traffic_keyed || !other;
        }
        self.keyed = self.traffic_keyed
            || (may_transmit
                && (message_audio
                    || (self.exempt_release
                        && self.now.saturating_sub(self.last_audio) < self.release_hang)));
        if !self.keyed {
            self.exempt_release = false;
            self.tails.unkeyed(self.now);
        }
        if self.keyed
            && !self.suppress_release
            && (ordinary
                || (telemetry_audio
                    && !matches!(
                        rendered_source,
                        Some(Source::Announcement(_) | Source::Tail(_))
                    )))
        {
            for announcement in &mut self.announcements {
                if announcement.enabled && announcement.announcement.interval_ms == 0 {
                    announcement.release_pending = true;
                }
            }
        }
        let working_sample = self.working_sample(working && self.keyed);
        let gain = if input.is_some() {
            self.telemetry.gain_step(receive)
        } else {
            self.telemetry.gain
        };
        let local = if self.repeats_local() && receiving && self.traffic_keyed && !suppress_repeat {
            input.map_or(0.0, |samples| samples[0])
        } else {
            0.0
        };
        let link = if may_transmit && linked && !suppress_repeat {
            link_sample
        } else {
            0.0
        };
        let telemetry_input = if local_output {
            telemetry_sample[0]
        } else {
            0.0
        };
        let telemetry = telemetry_input * gain;
        let regeneration_output = regeneration.filter(|_| may_transmit).unwrap_or(0.0);
        let text_admitted = regeneration.is_none()
            && !inhibited
            && may_transmit
            && self.traffic_keyed
            && !suppress_repeat;
        if let Some(output) = parrot_output {
            if let Some(branches) = output.branches {
                *branches.public_telemetry_input = telemetry_input;
                *branches.regeneration = regeneration_output;
                if !text_admitted {
                    *branches.incoming_text = 0.0;
                }
                if regeneration.is_none() && !inhibited {
                    *branches.voice = local + link;
                    *branches.public_telemetry = telemetry;
                } else {
                    *branches.voice = 0.0;
                    *branches.public_telemetry = 0.0;
                }
            }
            if rendered_source == Some(Source::Parrot) && made != 0 {
                *output.parrot_active = true;
            }
            *output.parrot = if rendered_source == Some(Source::Parrot) && made != 0 {
                telemetry
            } else {
                0.0
            };
            if let Some(reply) = output.reply {
                *reply = PeerReplySample {
                    suppress_repeat,
                    broadcast: if made == 0
                        || peer_status
                        || rendered_source == Some(Source::Parrot)
                    {
                        // Parrot playback already belongs to the common program.
                        None
                    } else if policy.is_some_and(|p| p.destination != PlaybackDestination::Local) {
                        Some(PublicTelemetry::Peers(telemetry_sample[0] * gain))
                    } else if regeneration.is_none() {
                        Some(PublicTelemetry::StationMonitor(telemetry))
                    } else {
                        None
                    },
                    ..Default::default()
                };
                if let Some((target, false)) = reply_target {
                    if made != 0 {
                        reply.target = target;
                        reply.sample = telemetry_sample[0];
                    }
                }
            }
        }
        if regeneration.is_some() {
            (
                regeneration_output,
                TransmitClass::Regeneration,
                may_transmit,
            )
        } else if inhibited {
            (0.0, TransmitClass::Programme, false)
        } else {
            let incoming_text = if text_admitted {
                local_media.unwrap_or(0.0)
            } else {
                0.0
            };
            (
                local + link + telemetry + incoming_text + working_sample.unwrap_or(0.0),
                TransmitClass::Programme,
                (local_output && (telemetry_audio || continuing_media))
                    || (text_admitted && local_media.is_some())
                    || working_sample.is_some(),
            )
        }
    }
}

#[cfg(test)]
mod tests;

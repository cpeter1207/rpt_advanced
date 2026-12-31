//! Serialized peer work, protocol-specific ingress, and native egress composition.
use super::{
    dispatcher::PeerWake,
    outbound::{EgressObservation, EgressStatistics, Outbound},
    ring::{
        FinishState, InboundObserver, InboundPolicy, InboundProducer, InboundRing, Observation,
        RingError,
    },
    source_clock::SourceClock,
    status_audio::{DecodedMeter, PeerMeasurements, PeerReaders},
};
use crate::{
    Error, log_error,
    services::{HostServices, PeerInput, PeerIo, SourceCompletion, SourceInput},
};
use rpt_advanced_core::runtime::GenerationWork;
use rpt_advanced_core::{
    audio::LinkAudioConsumer,
    link::{
        ClassifiedText, HumanMessage, Peer, PeerReply, Protocol, ProtocolId, RegenerationOrigin,
        TextAudience, TextOrigin, classify_asl,
    },
};
use rtrb::{Consumer, Producer, RingBuffer};
pub(super) mod source;
use source::{Decoded, SourceIngress};
use std::{
    ffi::{CString, c_void},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type QueuedCommand = (Command, Option<Arc<GenerationWork>>);

/// Work copied by control and executed only by the serialized peer owner.
pub enum Command {
    /// Wire text, with explicit best-effort advisory semantics for K messages.
    Text {
        /// NUL-terminated payload.
        text: CString,
        /// Failure must not disconnect an advisory K exchange.
        advisory: bool,
    },
    /// Literal protocol-native human text; rejection drops only this message.
    HumanText {
        /// Original represented sender, never command authority.
        sender: String,
        /// Original body, never synthesized peer PCM or control text.
        body: Arc<str>,
    },
    /// Prepared replacement generation endpoints; the old ingress becomes terminal.
    Redirect {
        /// Unique replacement inbound producer.
        inbound: InboundProducer,
        /// Unique replacement native outbound consumer.
        outbound: LinkAudioConsumer,
        /// Prepared peer ingress graph identity, installed with these endpoints.
        ingress_graph_generation: u64,
        /// Resolved node setting, applied before this generation admits source PCM.
        dtmf_muting: bool,
    },
}
/// Source and clock captured before the peer owner releases copied signaling.
#[derive(Clone)]
pub struct SignalReceipt {
    pub(crate) at: u64,
    epoch: u64,
    pub(crate) reply: PeerReply,
    pub(crate) regeneration: Option<RegenerationOrigin>,
}
impl SignalReceipt {
    fn capture(input: &InboundProducer, at: u64) -> Self {
        let reply = input.signals().reply_target();
        let epoch = input.epoch();
        Self {
            at,
            epoch,
            regeneration: reply
                .regeneration_origin()
                .filter(|_| epoch == input.epoch()),
            reply,
        }
    }
}
/// Copied peer events for the serialized core control owner.
pub enum Event {
    /// Strictly parsed protocol text requiring topology/relay policy.
    Text(Vec<u8>),
    /// Signaling with its exact transport and monotonic receipt time.
    ReceivedText(Vec<u8>, SignalReceipt),
    /// Completed digit with receipt-time signaling authority.
    ReceivedDigit(char, SignalReceipt),
    /// Actual source unkey with its original transport fence.
    ReceivedUnkey(SignalReceipt),
    /// Validated human text, distinct from controller signaling and commands.
    HumanText(HumanMessage),
    /// Literal completed digit from the ingress.
    Digit(char),
    /// Legacy session timeout/end hint. Modular collectors own their deadlines.
    LegacyDigitBoundary,
    /// Actual source unkey, reserved for variable-argument remote-base commands.
    RemoteUnkey(u64),
    /// Replacement ingress is installed; control may acknowledge old-generation detachment.
    Redirected(InboundObserver),
}

/// Events handed to the station owner carry the receipt for each transport signal.
pub(crate) enum ReceivedEvent {
    Text(Vec<u8>, SignalReceipt),
    Digit(char, SignalReceipt),
    Unkey(SignalReceipt),
    HumanText(HumanMessage),
    LegacyDigitBoundary,
    Redirected(InboundObserver),
}

/// Whether the remote `app_rpt` negotiated explicit radio key controls.
#[derive(Clone, Copy)]
enum RadioControlState {
    /// Wait for negotiation, then allow legacy PCM keying after the deadline.
    Negotiating(Option<u64>),
    /// A `!NEWKEY!` negotiation permits key and unkey control events.
    Allowed,
    /// The compatibility timeout permits radio-key events when text is missing.
    LegacyAllowed,
    /// The peer explicitly selected PCM-based keying with `!NEWKEY1!`.
    Disabled,
}

/// app_rpt's compatibility window before falling back to audio-frame keying.
const RADIO_CONTROL_NEGOTIATION_TIMEOUT_MS: u64 = 2_000;

/// Current direct-peer media snapshot; combine with core LinkStatus for routing/retry intent.
pub struct MediaSnapshot {
    /// Bounded egress observations copied without borrowing the peer owner.
    pub egress: EgressObservation,
    /// Negotiated decoded input rate; divide input-unit ring fields by this for seconds.
    pub input_rate: u32,
    /// Native receiver qualification currently active.
    pub receiving: bool,
    /// Terminal connection state, independent of audio-generation replacement.
    pub ended: bool,
    /// First valid downstream responder from the current/last completed receive burst.
    pub selected_source: Option<String>,
    /// Released ring counters, including occupancy/reserve/target, drift and missing PCM.
    pub ring: Observation,
    /// Copied host jitter/ingress counters when this peer exposes them.
    pub peer: Option<PeerObservation>,
}
/// Source-rate peer metrics copied from the optional host observation tail.
pub type PeerObservation = crate::abi::rptadv_peer_observation_v1;

mod observation;
#[cfg(target_os = "linux")]
pub(crate) mod status;
use observation::PeerObservationCache;
pub(crate) use observation::describe as describe_peer_observation;
/// Single control producer/event consumer; never borrowed by audio callbacks.
pub struct PeerControl {
    callsign: String,
    #[cfg(target_os = "linux")]
    pub(crate) codec: Option<String>,
    can_forward_text: bool,
    text_identity: Arc<TextIdentity>,
    egress: Arc<EgressStatistics>,
    commands: Producer<QueuedCommand>,
    events: Consumer<ReceivedEvent>,
    stop: Arc<AtomicBool>,
    remote_hung_up: Arc<AtomicBool>,
    wake: PeerWake,
    observer: InboundObserver,
    meters: PeerReaders,
    ingress_graph_generation: Arc<AtomicU64>,
    peer_observation: Arc<PeerObservationCache>,
    #[cfg(target_os = "linux")]
    receive_status: Arc<status::ReceiveStatus>,
    #[cfg(target_os = "linux")]
    pub(crate) status_connected: bool,
    #[cfg(target_os = "linux")]
    pub(crate) status_outgoing: bool,
    #[cfg(test)]
    owner_thread: Arc<std::sync::Mutex<Option<thread::ThreadId>>>,
}
impl PeerControl {
    /// Publish a station-generation fence before attaching/publishing its reader.
    pub fn bind_text_generation(&self, generation: u64) -> TextOrigin {
        self.text_identity
            .station
            .store(generation, Ordering::Release);
        self.text_origin()
    }
    /// Stable transport identity shared across this connection's ring replacements.
    pub(crate) fn connection_generation(&self) -> u64 {
        self.text_identity.connection
    }
    /// Snapshot this authenticated connection's current local-media generation.
    pub fn text_origin(&self) -> TextOrigin {
        self.text_identity.snapshot()
    }
    /// Copied per-connection capability; does not borrow the serial I/O owner.
    pub fn can_forward_text(&self) -> bool {
        self.can_forward_text
    }
    /// Immutable authenticated callsign for protocol-specific announcements.
    pub fn callsign(&self) -> &str {
        &self.callsign
    }
    /// Publish a control-resolved eligibility bit; the audio owner reads no timers.
    pub fn set_telemetry_allowed(&self, allowed: bool) {
        self.observer.signals().set_telemetry_allowed(allowed);
    }
    /// Capture this exact inbound endpoint for source-addressed command replies.
    pub fn reply_target(&self) -> rpt_advanced_core::link::PeerReply {
        self.observer.signals().reply_target()
    }
    /// Preserve the protocol's immutable ring policy when preparing a generation.
    pub(crate) fn inbound_policy(&self) -> InboundPolicy {
        self.observer.policy()
    }
    /// Queue bounded work, returning the boxed command to the caller when full.
    pub fn send(&mut self, command: Command) -> Result<(), Box<Command>> {
        self.send_for_station(command, None)
    }
    /// Carry the current station permit on the same bounded queue as its redirect.
    pub(crate) fn send_for_station(
        &mut self,
        command: Command,
        owner: Option<&Arc<GenerationWork>>,
    ) -> Result<(), Box<Command>> {
        let owner = owner.filter(|_| self.text_identity.protocol == ProtocolId::EchoLink as u32);
        self.commands
            .push((command, owner.cloned()))
            .map_err(|rtrb::PushError::Full((command, _))| Box::new(command))?;
        self.wake.notify();
        Ok(())
    }
    /// Signal-only handle for the off-audio media distributor.
    pub(crate) fn wake(&self) -> PeerWake {
        self.wake.clone()
    }
    /// Read terminal state without copying diagnostics; this is not quiescence.
    pub(crate) fn ended(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    /// Read the remote hangup cause after observing that this connection ended.
    pub(crate) fn remote_hung_up(&self) -> bool {
        self.remote_hung_up.load(Ordering::Acquire)
    }
    /// Read one copied event using the compatibility view of transport signaling.
    pub fn event(&mut self) -> Option<Event> {
        self.received_event().map(|event| match event {
            ReceivedEvent::Text(text, _) => Event::Text(text),
            ReceivedEvent::Digit(digit, _) => Event::Digit(digit),
            ReceivedEvent::Unkey(receipt) => Event::RemoteUnkey(receipt.at),
            ReceivedEvent::HumanText(message) => Event::HumanText(message),
            ReceivedEvent::LegacyDigitBoundary => Event::LegacyDigitBoundary,
            ReceivedEvent::Redirected(observer) => Event::Redirected(observer),
        })
    }
    /// Preserve receipt metadata for the real serialized command owner.
    pub(crate) fn received_event(&mut self) -> Option<ReceivedEvent> {
        // ACCEPT can reach the caller before this station's first audio
        // generation is published. Keep that first human message queued.
        let queued = self.events.peek().ok()?;
        if matches!(queued, ReceivedEvent::HumanText(message)
                if message.origin.station_generation == 0
                    && self.text_identity.station.load(Ordering::Acquire) == 0)
        {
            return None;
        }
        let mut event = self.events.pop().ok()?;
        if let ReceivedEvent::HumanText(message) = &mut event {
            if message.origin.station_generation == 0 {
                message.origin = self.text_origin();
            }
        }
        if let ReceivedEvent::Redirected(observer) = &event {
            self.observer = observer.clone();
        }
        Some(event)
    }
    /// Bind control attribution before the first connection publication.
    #[cfg(target_os = "linux")]
    pub(crate) fn with_status_direction(mut self, outgoing: bool) -> Self {
        self.status_outgoing = outgoing;
        self
    }

    /// Take one recorded transport transition without polling the latest key state.
    #[cfg(target_os = "linux")]
    pub(crate) fn take_receive_status_edge(&self) -> Option<(u64, bool)> {
        self.receive_status.next()
    }

    /// Bind the connection to public status without replaying pre-publication edges.
    #[cfg(target_os = "linux")]
    pub(crate) fn discard_receive_status_edges(&self) {
        self.receive_status.discard();
    }

    /// Last provider key observation, or unknown before any observation.
    #[cfg(target_os = "linux")]
    pub(crate) fn receive_status_key(&self) -> Option<bool> {
        self.receive_status.key()
    }

    /// A saturated status reader requires resynchronization without stopping peer media.
    #[cfg(target_os = "linux")]
    pub(crate) fn receive_status_lost(&self) -> bool {
        self.receive_status.lost()
    }

    /// Read the current direct-peer PCM stages without borrowing its media owner.
    pub(crate) fn status_meters(&self) -> PeerMeasurements {
        let graph = self.ingress_graph_generation.load(Ordering::Acquire);
        PeerMeasurements {
            native_ingress: self.observer.native_ingress(),
            #[cfg(target_os = "linux")]
            provider_output: self.observer.provider_output(),
            ..self.meters.readings((graph != 0).then_some(graph))
        }
    }

    /// Copy diagnostics on control without formatting or allocating on audio workers.
    pub fn snapshot(&self) -> Result<MediaSnapshot, RingError> {
        let signal = self.observer.signals();
        let edge = signal.activity_edge();
        let mut source = [0; 64];
        let selected_source = signal
            .selected_source(
                if edge & 1 == 0 {
                    edge.saturating_sub(1)
                } else {
                    edge
                },
                &mut source,
            )
            .map(str::to_owned);
        Ok(MediaSnapshot {
            egress: self.egress.snapshot(),
            input_rate: self.observer.rate(),
            receiving: edge & 1 != 0,
            // A retired ring reaches EOF before control receives Redirected.
            // Only the session stop flag means the peer itself has ended.
            ended: self.ended(),
            selected_source,
            ring: self.observer.observe()?,
            peer: self.peer_observation.load(),
        })
    }
    /// Stop is out-of-band so a full work queue cannot prevent teardown.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.observer.signals().end();
        self.wake.notify();
    }

    /// Retain the identity of this stop request until its registration has detached.
    #[cfg(target_os = "linux")]
    pub(crate) fn request_retirement(&self) -> Arc<AtomicBool> {
        self.stop();
        Arc::clone(&self.stop)
    }

    #[cfg(test)]
    pub(crate) fn owner_thread(&self) -> Option<thread::ThreadId> {
        *self.owner_thread.lock().unwrap()
    }
}
impl Drop for PeerControl {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One prepared peer session, stepped by exactly one synchronous or retained owner.
pub struct PeerSession {
    text_identity: Arc<TextIdentity>,
    io: PeerIo,
    inbound: InboundProducer,
    decoded_meter: DecodedMeter,
    ingress_graph_generation: Arc<AtomicU64>,
    peer_observation: Arc<PeerObservationCache>,
    #[cfg(target_os = "linux")]
    receive_status: Arc<status::ReceiveStatus>,
    pending_input: Option<PendingInput>,
    pending_pcm: [f32; MAX_PEER_INPUT_SAMPLES],
    source_finish: Option<u64>,
    deferred_source: Option<(u64, SignalReceipt)>,
    source_completion: SourceCompletion,
    source_dirty: bool,
    source_terminal: bool,
    asl_tail_epoch: Option<u64>,
    source: Option<SourceIngress>,
    peer: Peer,
    local: String,
    remote: String,
    commands: Consumer<QueuedCommand>,
    events: Producer<ReceivedEvent>,
    pending_remote_unkey: Option<SignalReceipt>,
    stop: Arc<AtomicBool>,
    remote_hung_up: Arc<AtomicBool>,
    wake: PeerWake,
    outbound: Outbound,
    edge: u64,
    query_epoch: Option<u64>,
    replied_newkey: bool,
    radio_control: RadioControlState,
    asl_radio: AslWatch,
    async_epoch: Option<Instant>,
    last_text_failure_ms: Option<u64>,
    #[cfg(test)]
    owner_thread: Arc<std::sync::Mutex<Option<thread::ThreadId>>>,
}

static NEXT_TEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

// Keep one copied edge under queue pressure; stop reading further source events
// until it is queued, preserving digit/unkey order without closing the call.
fn flush_remote_unkey(
    events: &mut Producer<ReceivedEvent>,
    pending: &mut Option<SignalReceipt>,
) -> bool {
    let Some(receipt) = pending.as_ref() else {
        return true;
    };
    if events.push(ReceivedEvent::Unkey(receipt.clone())).is_err() {
        return false;
    }
    *pending = None;
    true
}

struct TextIdentity {
    station: AtomicU64,
    connection: u64,
    peer: String,
    protocol: u32,
}
impl TextIdentity {
    fn snapshot(&self) -> TextOrigin {
        TextOrigin {
            station_generation: self.station.load(Ordering::Acquire),
            connection_generation: self.connection,
            peer: self.peer.clone(),
            protocol: self.protocol,
        }
    }
}

const MAX_PEER_INPUT_SAMPLES: usize = 4096;
const MAX_ASYNC_READS_PER_STEP: usize = 64;

/// The sole partly admitted event; later host events must wait behind it.
enum PendingInput {
    Audio {
        next: usize,
        len: usize,
        epoch: u64,
        asl: Option<AslPcm>,
        fallback_deadline: Option<u64>,
    },
    Gap(u64),
}

const ASL_SILENCE_NS: u64 = 1_000_000_000;
type AslObservation = crate::abi::rptadv_asl_radio_ingress_v1;

#[derive(Clone, Copy)]
struct AslPcm {
    serial: u64,
    born: u64,
    expires: u64,
}

impl AslPcm {
    fn current(self, observation: AslObservation) -> bool {
        observation.release_serial == self.serial
            && observation.key_serial == self.serial
            && observation.voice_serial == self.serial
            && observation.now_ns < self.expires
            && observation.now_ns < self.born.saturating_add(ASL_SILENCE_NS)
    }
}

#[derive(Default)]
struct AslWatch {
    station_at_observation: Option<u64>,
    enabled: bool,
    serial: Option<u64>,
    cutoff: u64,
    end: u64,
    last_born: u64,
    deadline: u64,
}

impl AslWatch {
    // The gateway uses boot-relative CLOCK_MONOTONIC. Mixer timestamps start
    // at the station clock epoch. Transfer the remaining duration only.
    fn station_deadline(&self, provider_now: u64, provider_deadline: u64) -> u64 {
        self.station_at_observation
            .zip(provider_deadline.checked_sub(provider_now))
            .map_or(0, |(station, remaining)| station.saturating_add(remaining))
    }
    // A new verified release always wins, including with a positive key and
    // already queued PCM in the same station control snapshot.
    fn observe(&mut self, snapshot: AslObservation) -> bool {
        if self.serial != Some(snapshot.release_serial) {
            if self.serial.is_some() || snapshot.release_serial != 0 {
                self.cutoff = self.cutoff.max(snapshot.now_ns);
            }
            self.serial = Some(snapshot.release_serial);
            self.deadline = 0;
            return true;
        }
        if self.deadline != 0
            && (snapshot.key_serial != snapshot.release_serial
                || snapshot.voice_serial != snapshot.release_serial
                || snapshot.now_ns >= self.deadline)
        {
            self.deadline = 0;
            return true;
        }
        false
    }

    fn admit(&mut self, snapshot: AslObservation, frames: usize) -> Option<AslPcm> {
        let end = snapshot.pcm_position.checked_add(snapshot.pcm_frames)?;
        let pcm = AslPcm {
            serial: snapshot.release_serial,
            born: snapshot.pcm_born_ns,
            expires: snapshot.pcm_expires,
        };
        if self.serial != Some(pcm.serial)
            || frames == 0
            || snapshot.pcm_frames != frames as u64
            || snapshot.pcm_position < self.end
            || end > snapshot.tagged_through
            || pcm.born <= self.cutoff
            || pcm.born > snapshot.now_ns
            || !pcm.current(snapshot)
        {
            return None;
        }
        self.end = end;
        Some(pcm)
    }

    fn accepted(&mut self, pcm: AslPcm) -> Option<u64> {
        // Split packets keep their original birth. A retained suffix or a
        // repeated observation cannot stretch its previously armed deadline.
        if pcm.born <= self.last_born {
            return None;
        }
        self.last_born = pcm.born;
        self.deadline = pcm.born.saturating_add(ASL_SILENCE_NS);
        Some(self.deadline)
    }
}

/// Pending operations are bounded independently of established peer count.
const PENDING_ATTACH_CAPACITY: usize = 1024;

/// Bounded peer ownership: one round-robin thread for synchronous hosts, with
/// individually retained callbacks for hosts that provide async peer steps.
pub struct PeerIoWorker {
    pending: Producer<Box<PeerSession>>,
    incoming: Option<Consumer<Box<PeerSession>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    async_peers: Vec<AsyncPeer>,
    epoch: Instant,
    #[cfg(test)]
    fail_next_spawn: bool,
}
struct AsyncPeer {
    services: HostServices,
    registration: NonNull<c_void>,
    stop: Arc<AtomicBool>,
    reply: PeerReply,
    session: NonNull<c_void>,
    destroy: unsafe fn(*mut c_void),
    wake: PeerWake,
}
// SAFETY: the stable heap allocation moves only as a raw owner token. The host
// serializes callbacks; detach quiesces them before the Box is reconstructed.
unsafe impl Send for AsyncPeer {}
impl AsyncPeer {
    fn signal_stop(&self) {
        self.wake.close();
        self.stop.store(true, Ordering::Release);
        self.reply.retire();
        self.services.peer_step_stop(self.registration);
    }
    fn detach(self) {
        self.wake.close();
        while !self.wake.is_quiescent() {
            thread::yield_now();
        }
        self.services.peer_step_detach(self.registration);
        // SAFETY: detach guarantees no callback still borrows this peer.
        unsafe { (self.destroy)(self.session.as_ptr()) };
    }
}
unsafe fn destroy_session<T>(raw: *mut c_void) {
    drop(unsafe { Box::from_raw(raw.cast::<T>()) });
}

unsafe extern "C" fn retained_step(context: *mut c_void) -> i32 {
    let Some(session) = (unsafe { context.cast::<PeerSession>().as_mut() }) else {
        return -1;
    };
    let Some(epoch) = session.async_epoch else {
        session.fail("owner without a registered epoch", Error::Thread);
        return -1;
    };
    let now_ms = epoch.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    match catch_unwind(AssertUnwindSafe(|| session.step(now_ms))) {
        Ok(Ok(())) => 0,
        Ok(Err(_)) => -1,
        Err(_) => {
            session.fail("owner panic", Error::Thread);
            -1
        }
    }
}
impl PeerIoWorker {
    /// Prepare the owner; a poll thread starts only for a synchronous host.
    pub fn start(epoch: Instant) -> std::io::Result<Self> {
        let (pending, incoming) = RingBuffer::<Box<PeerSession>>::new(PENDING_ATTACH_CAPACITY);
        let stop = Arc::new(AtomicBool::new(false));
        Ok(Self {
            pending,
            incoming: Some(incoming),
            stop,
            thread: None,
            async_peers: Vec::new(),
            epoch,
            #[cfg(test)]
            fail_next_spawn: false,
        })
    }

    fn spawn_thread(
        &mut self,
        mut incoming: Consumer<Box<PeerSession>>,
    ) -> std::io::Result<JoinHandle<()>> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_spawn) {
            return Err(std::io::Error::other("injected peer owner spawn failure"));
        }
        let worker_stop = Arc::clone(&self.stop);
        let epoch = self.epoch;
        thread::Builder::new()
            .name("rpt-peer-io".into())
            .spawn(move || {
                let mut sessions: Vec<Box<PeerSession>> = Vec::new();
                loop {
                    while let Ok(session) = incoming.pop() {
                        if sessions.try_reserve(1).is_ok() {
                            sessions.push(session);
                        } else {
                            // Only this new admission ends; existing owners keep running.
                            session.fail("owner admission allocation", Error::Allocation);
                        }
                    }
                    if worker_stop.load(Ordering::Acquire) {
                        for session in &sessions {
                            session.stop();
                        }
                        break;
                    }
                    let mut index = 0;
                    while index < sessions.len() {
                        let now_ms = epoch.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                        if sessions[index].step(now_ms).is_err() {
                            sessions.swap_remove(index);
                        } else {
                            index += 1;
                        }
                    }
                    thread::park_timeout(if sessions.is_empty() {
                        Duration::from_millis(10)
                    } else {
                        Duration::from_millis(1)
                    });
                }
            })
    }

    /// Transfer a prepared peer without blocking or growing the bounded queue.
    pub fn attach(&mut self, session: PeerSession) -> Result<(), Box<PeerSession>> {
        self.reap();
        let mut session = Box::new(session);
        if self.stop.load(Ordering::Acquire) {
            return Err(session);
        }
        if let Some(owner) = session.io.async_owner() {
            let stop = Arc::clone(&session.stop);
            let reply = session.inbound.observer().signals().reply_target();
            let wake = session.wake.clone();
            session.async_epoch = Some(self.epoch);
            return self.register_session(owner, session, retained_step, stop, reply, wake);
        }
        if self.thread.is_none() {
            let Some(incoming) = self.incoming.take() else {
                return Err(session);
            };
            let thread = self.spawn_thread(incoming);
            self.thread = match thread {
                Ok(thread) => Some(thread),
                Err(_) => {
                    self.stop.store(true, Ordering::Release);
                    return Err(session);
                }
            };
        }
        let Some(thread) = self.thread.as_ref().filter(|thread| !thread.is_finished()) else {
            return Err(session);
        };
        self.pending
            .push(session)
            .map_err(|rtrb::PushError::Full(session)| session)?;
        thread.thread().unpark();
        Ok(())
    }

    fn register_session<T>(
        &mut self,
        (services, peer): (HostServices, *mut c_void),
        session: Box<T>,
        step: unsafe extern "C" fn(*mut c_void) -> i32,
        stop: Arc<AtomicBool>,
        reply: PeerReply,
        wake: PeerWake,
    ) -> Result<(), Box<T>> {
        if self.stop.load(Ordering::Acquire) || self.async_peers.try_reserve(1).is_err() {
            return Err(session);
        }
        // The provider may invoke step before returning. Never borrow a moved
        // session until the paired host detach has quiesced its registration.
        let context = Box::into_raw(session);
        let registration =
            match unsafe { services.peer_step_attach(peer, Some(step), context.cast()) } {
                Ok(value) => value,
                Err(_) => return Err(unsafe { Box::from_raw(context) }),
            };
        services.attach_wake(&wake, registration);
        self.async_peers.push(AsyncPeer {
            services,
            registration,
            stop,
            reply,
            wake,
            session: NonNull::new(context.cast()).unwrap(),
            destroy: destroy_session::<T>,
        });
        Ok(())
    }

    pub(crate) fn attach_private(
        &mut self,
        io: PeerIo,
        reply: PeerReply,
        capacity: usize,
    ) -> Result<super::private_phone::Control, Error> {
        self.reap();
        let owner = io.async_owner().ok_or(Error::Admission)?;
        let (session, control) =
            super::private_phone::Session::new(io, reply.clone(), self.epoch, capacity)?;
        let stop = Arc::clone(&session.stop);
        let wake = session.wake.clone();
        self.register_session(
            owner,
            Box::new(session),
            super::private_phone::step,
            stop,
            reply,
            wake,
        )
        .map_err(|_| Error::Thread)?;
        Ok(control)
    }

    /// Reclaim disconnected async generations off the executor callback.
    pub fn reap(&mut self) {
        let mut index = 0;
        while index < self.async_peers.len() {
            if self.async_peers[index].stop.load(Ordering::Acquire) {
                self.async_peers[index].wake.close();
                if !self.async_peers[index].wake.is_quiescent() {
                    index += 1;
                    continue;
                }
                let peer = self.async_peers.swap_remove(index);
                peer.signal_stop();
                peer.detach();
            } else {
                index += 1;
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn owns_session(&self, stop: &Arc<AtomicBool>) -> bool {
        self.async_peers
            .iter()
            .any(|peer| Arc::ptr_eq(&peer.stop, stop))
    }

    /// Signal all owners, then wait off-callback before releasing peer handles.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for peer in &self.async_peers {
            peer.signal_stop();
        }
        for peer in self.async_peers.drain(..) {
            peer.detach();
        }
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}
impl Drop for PeerIoWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

impl PeerSession {
    /// Complete peer preparation before the core's final attach gate.
    pub fn prepare(
        mut io: PeerIo,
        outbound: LinkAudioConsumer,
        local: &str,
        remote: &str,
        dtmf_muting: bool,
    ) -> Result<(Self, PeerControl), Error> {
        if io.identity().protocol() == rpt_advanced_core::link::ProtocolId::Phone {
            return Err(Error::Admission);
        }
        let peer = Peer::new(remote).map_err(|_| Error::Reservation)?;
        if rpt_advanced_core::config::NodeId::new(local).is_err() || local.contains('\0') {
            return Err(Error::Reservation);
        }
        let rate = io.rate();
        let mut outbound = Outbound::new(rate, outbound)?;
        #[cfg(target_os = "linux")]
        let codec = io.codec();
        #[cfg(target_os = "linux")]
        outbound.set_wire_codec(codec.as_deref());
        let egress_meters = outbound.status_meters(io.prepared_media());
        let (decoded_meter, decoded_reader) = DecodedMeter::new(rate);
        let ingress_graph_generation = Arc::new(AtomicU64::new(0));
        let source = io.source_media();
        if source && io.rate() != 8000 {
            return Err(Error::UnsupportedFormat);
        }
        let (inbound, _input) = InboundRing::open_receiver(
            io.rate(),
            if source {
                InboundPolicy::Echo
            } else {
                InboundPolicy::Peer
            },
        )
        .map_err(|_| Error::Allocation)?;
        if !source {
            io.send_text(c"!NEWKEY1!")?;
        }
        let (commands, incoming) = RingBuffer::new(64);
        let (events, outgoing) = RingBuffer::new(64);
        let stop = Arc::new(AtomicBool::new(false));
        let remote_hung_up = Arc::new(AtomicBool::new(false));
        let wake = PeerWake::default();
        let peer_observation = Arc::new(PeerObservationCache::new());
        #[cfg(target_os = "linux")]
        let receive_status = Arc::new(status::ReceiveStatus::default());
        let text_identity = Arc::new(TextIdentity {
            station: AtomicU64::new(0),
            connection: NEXT_TEXT_CONNECTION.fetch_add(1, Ordering::Relaxed),
            peer: remote.into(),
            protocol: io.identity().protocol() as u32,
        });
        #[cfg(test)]
        let owner_thread = Arc::new(std::sync::Mutex::new(None));
        let observer = inbound.observer();
        observer.signals().bind_peer_callsign(io.callsign());
        let control = PeerControl {
            callsign: io.callsign().to_owned(),
            #[cfg(target_os = "linux")]
            codec,
            can_forward_text: io.can_forward_text(),
            text_identity: Arc::clone(&text_identity),
            egress: outbound.statistics.clone(),
            commands,
            events: outgoing,
            stop: stop.clone(),
            remote_hung_up: Arc::clone(&remote_hung_up),
            wake: wake.clone(),
            observer,
            meters: PeerReaders::new(rate, decoded_reader, egress_meters),
            ingress_graph_generation: Arc::clone(&ingress_graph_generation),
            peer_observation: Arc::clone(&peer_observation),
            #[cfg(target_os = "linux")]
            receive_status: Arc::clone(&receive_status),
            #[cfg(target_os = "linux")]
            status_connected: false,
            #[cfg(target_os = "linux")]
            status_outgoing: false,
            #[cfg(test)]
            owner_thread: Arc::clone(&owner_thread),
        };
        Ok((
            Self {
                text_identity,
                io,
                inbound,
                decoded_meter,
                ingress_graph_generation,
                peer_observation,
                #[cfg(target_os = "linux")]
                receive_status,
                pending_input: None,
                pending_pcm: [0.0; MAX_PEER_INPUT_SAMPLES],
                source_finish: None,
                deferred_source: None,
                source_completion: SourceCompletion::Pending,
                source_dirty: false,
                source_terminal: false,
                asl_tail_epoch: None,
                source: if source {
                    Some(SourceIngress::new(dtmf_muting)?)
                } else {
                    None
                },
                peer,
                local: local.into(),
                remote: remote.into(),
                commands: incoming,
                events,
                pending_remote_unkey: None,
                stop,
                remote_hung_up,
                wake,
                outbound,
                edge: 0,
                query_epoch: None,
                replied_newkey: false,
                radio_control: if source {
                    RadioControlState::Disabled
                } else {
                    RadioControlState::Negotiating(None)
                },
                asl_radio: AslWatch::default(),
                async_epoch: None,
                last_text_failure_ms: None,
                #[cfg(test)]
                owner_thread,
            },
            control,
        ))
    }
    /// Bind the physical stream before publishing this session to its peer owner.
    pub(crate) fn bind_clock(&mut self, clock: Arc<SourceClock>) {
        self.outbound.bind_clock(clock);
    }
    pub(crate) fn bind_media_isolation(
        &mut self,
        isolation: Arc<rpt_advanced_core::link::MediaIsolation>,
    ) {
        self.inbound
            .signals()
            .reply_target()
            .bind_media_isolation(Arc::clone(&isolation));
        self.outbound.bind_media_isolation(isolation);
    }
    fn signal_receipt(&self, step_ms: u64) -> SignalReceipt {
        let at = self.async_epoch.map_or(step_ms, |epoch| {
            epoch.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
        });
        SignalReceipt::capture(&self.inbound, at)
    }
    fn event(&mut self, event: ReceivedEvent) -> Result<(), Error> {
        self.events.push(event).map_err(|_| Error::Write)
    }
    #[cfg(test)]
    fn text(&mut self, bytes: Vec<u8>, at: u64) -> Result<(), Error> {
        self.received_text(bytes, SignalReceipt::capture(&self.inbound, at))
    }
    fn received_text(&mut self, bytes: Vec<u8>, receipt: SignalReceipt) -> Result<(), Error> {
        let Some(protocol) = Protocol::parse(&bytes) else {
            if let ClassifiedText::Human(message) =
                classify_asl(self.text_identity.snapshot(), &bytes)
            {
                // A full local event queue rejects only the newest human message,
                // never a healthy peer connection or its unrelated audio/control.
                let _ = self.events.push(ReceivedEvent::HumanText(message));
            }
            return Ok(());
        };
        match protocol {
            Protocol::NewKey => {
                if matches!(self.radio_control, RadioControlState::Negotiating(_)) {
                    self.radio_control = RadioControlState::Allowed;
                }
                if matches!(self.radio_control, RadioControlState::Allowed) && !self.replied_newkey
                {
                    self.replied_newkey = true;
                    // app_rpt treats this legacy exchange as best-effort and only echoes once.
                    let _ = self.io.send_text(c"!NEWKEY!");
                }
            }
            // NEWKEY1 disables separate radio-key controls; PCM remains the fallback.
            Protocol::NewKey1 => {
                self.radio_control = RadioControlState::Disabled;
                #[cfg(target_os = "linux")]
                if self.inbound.signals().radio_keyed() {
                    self.receive_status.observe(receipt.at, false);
                }
                self.inbound.signals().set_radio_keyed(false);
            }
            Protocol::IaxKey => {
                self.io.send_text(c"!IAXKEY! 1 1 0 0")?;
            }
            Protocol::Disconnect => return Err(Error::RemoteHangup),
            Protocol::Key {
                ref destination,
                ref source,
                keyed,
                ..
            } => {
                let edge = self.inbound.signals().activity_edge();
                if edge == self.edge && edge & 1 != 0 {
                    if let Some(epoch) = self.query_epoch {
                        if self.peer.accept_key(epoch, destination, source, keyed) {
                            self.inbound
                                .signals()
                                .select_source(edge, self.peer.selected_source());
                        }
                    }
                }
                self.event(ReceivedEvent::Text(bytes, receipt))?;
            }
            // Addressed D messages retain their source and sequence through shared control.
            _ => self.event(ReceivedEvent::Text(bytes, receipt))?,
        }
        Ok(())
    }
    // An audio owner may unkey after the peer owner captures its activity edge.
    // Recheck that exact edge before sending the query prepared for this epoch.
    fn query(&mut self, edge: u64, epoch: u64) -> Result<(), Error> {
        if let Some(query) = self.peer.query(epoch, &self.local) {
            let query = CString::new(query).map_err(|_| Error::InvalidFrame)?;
            if self.inbound.signals().activity_edge() == edge && self.io.send_text(&query).is_ok() {
                self.query_epoch = Some(epoch);
            }
        }
        Ok(())
    }
    // The native receive ring owns the finite playout boundary. A single
    // already validated local suffix may join it; later transport reads may not.
    fn begin_asl_tail(&mut self, serial: Option<u64>, now_ns: u64, terminal: bool) {
        let epoch = self.inbound.signals().receive_epoch();
        self.asl_tail_epoch = Some(epoch);
        self.source_terminal = terminal;
        self.asl_radio.deadline = 0;
        self.asl_radio.cutoff = self.asl_radio.cutoff.max(now_ns);
        if !matches!(self.pending_input, Some(PendingInput::Audio {
            epoch: queued_epoch,
            asl: Some(pcm),
            ..
        }) if queued_epoch == epoch && Some(pcm.serial) == serial)
        {
            self.pending_input = None;
        }
    }

    fn poll_asl_tail(&mut self, now_ms: u64) -> Result<(), Error> {
        let epoch = self.asl_tail_epoch.ok_or(Error::Operation)?;
        if epoch & 1 != 0 || self.inbound.signals().receive_epoch() != epoch {
            self.pending_input = None;
        }
        if let Some(PendingInput::Audio { next, len, .. }) = self.pending_input.as_mut() {
            let samples = &self.pending_pcm[*next..*len];
            let accepted = self
                .inbound
                .write_received(samples, epoch)
                .map_err(|_| Error::Write)?;
            self.decoded_meter.accept(
                self.ingress_graph_generation.load(Ordering::Relaxed),
                self.text_identity.connection,
                None,
                now_ms,
                &samples[..accepted],
            );
            *next += accepted;
            if *next != *len {
                return self.io.set_deadline(10_000_000);
            }
            self.pending_input = None;
        }
        let token = match self.source_finish {
            Some(token) => token,
            None => {
                let token = self.inbound.finish().map_err(|_| Error::Write)?;
                self.source_finish = Some(token);
                token
            }
        };
        match self
            .inbound
            .finish_status(token)
            .map_err(|_| Error::Write)?
        {
            FinishState::Pending => self.io.set_deadline(10_000_000),
            FinishState::Drained | FinishState::Cancelled => {
                self.source_finish = None;
                self.asl_tail_epoch = None;
                self.inbound.signals().set_asl_watchdog(Some(0));
                self.inbound.signals().set_radio_keyed(false);
                if self.source_terminal {
                    Err(Error::RemoteHangup)
                } else {
                    Ok(())
                }
            }
            FinishState::Failed => Err(Error::Write),
        }
    }

    fn sync_asl_radio(&mut self) -> Result<Option<AslObservation>, Error> {
        let station_now = self.outbound.station_now_ns();
        let snapshot = match self.io.asl_radio_ingress() {
            Ok(snapshot) => snapshot,
            Err(Error::RemoteHangup) if self.asl_radio.enabled && self.asl_radio.deadline != 0 => {
                self.begin_asl_tail(self.asl_radio.serial, u64::MAX, true);
                return Ok(None);
            }
            Err(error) => {
                self.pending_input = None;
                self.inbound.signals().end();
                return Err(error);
            }
        };
        let active = snapshot.is_some() && matches!(self.radio_control, RadioControlState::Allowed);
        if !active {
            if self.asl_radio.enabled {
                self.pending_input = None;
                self.inbound.signals().set_asl_watchdog(None);
                self.inbound.signals().set_asl_receive_fenced(false);
                self.asl_radio = AslWatch::default();
            }
            return Ok(None);
        }
        let snapshot = snapshot.expect("active ASL watchdog has a bound snapshot");
        if self
            .asl_radio
            .serial
            .is_some_and(|serial| snapshot.release_serial < serial)
        {
            self.pending_input = None;
            self.inbound.signals().end();
            return Err(Error::InvalidFrame);
        }
        if !self.asl_radio.enabled {
            self.asl_radio.enabled = true;
            self.inbound.signals().set_pcm_hold_until(0);
            self.inbound.signals().prepare_asl_receive_fence();
            self.inbound.signals().set_asl_watchdog(Some(0));
            self.inbound.signals().set_asl_receive_fenced(true);
            self.pending_input = None;
        }
        self.asl_radio.station_at_observation = station_now;
        let previous_serial = self.asl_radio.serial;
        let had_accepted_audio = self.asl_radio.deadline != 0;
        if self.asl_radio.observe(snapshot) {
            if had_accepted_audio && self.inbound.signals().receive_epoch() & 1 == 0 {
                self.begin_asl_tail(previous_serial, snapshot.now_ns, false);
                return Ok(None);
            }
            self.inbound.signals().set_asl_receive_fenced(true);
            self.inbound.signals().set_asl_watchdog(Some(0));
            self.pending_input = None;
        }
        Ok(Some(snapshot))
    }

    fn flush_pending_input(
        &mut self,
        now_ms: u64,
        snapshot: Option<AslObservation>,
    ) -> Result<(), Error> {
        if let Some(PendingInput::Audio { asl: Some(pcm), .. }) = self.pending_input
            && !snapshot.is_some_and(|observation| pcm.current(observation))
        {
            self.pending_input = None;
            return Ok(());
        }
        let mut accepted_radio = None;
        let finished = match self.pending_input.as_mut() {
            Some(PendingInput::Audio {
                next,
                len,
                epoch,
                asl,
                fallback_deadline,
            }) => {
                let pending = &self.pending_pcm[*next..*len];
                let accepted = self
                    .inbound
                    .write_received(pending, *epoch)
                    .map_err(|_| Error::Write)?;
                self.decoded_meter.accept(
                    self.ingress_graph_generation.load(Ordering::Relaxed),
                    self.text_identity.connection,
                    None,
                    now_ms,
                    &pending[..accepted],
                );
                *next += accepted;
                if accepted != 0 {
                    accepted_radio = *asl;
                    if let Some(until) = *fallback_deadline
                        && self.inbound.signals().receive_epoch() == *epoch
                    {
                        self.inbound.signals().set_pcm_hold_until(until);
                    }
                }
                *next == *len
            }
            Some(PendingInput::Gap(remaining)) => {
                let chunk = (*remaining).min(MAX_PEER_INPUT_SAMPLES as u64);
                let accepted = self.inbound.gap(chunk).map_err(|_| Error::Write)?;
                *remaining -= accepted;
                *remaining == 0
            }
            None => return Ok(()),
        };
        if let Some(pcm) = accepted_radio
            && let Some(deadline) = self.asl_radio.accepted(pcm)
        {
            let expiry = snapshot.map_or(0, |obs| {
                self.asl_radio.station_deadline(obs.now_ns, deadline)
            });
            self.inbound.signals().set_asl_watchdog(Some(expiry));
        }
        if finished {
            self.pending_input = None;
        }
        Ok(())
    }
    fn start_source_finish(&mut self, now_ms: u64, receipt: &SignalReceipt) -> Result<bool, Error> {
        if self.source_finish.is_some() {
            return Ok(true);
        }
        let source = self.source.as_mut().ok_or(Error::Operation)?;
        let mut overflow = false;
        if !source.finish(&mut self.inbound, |digit| {
            self.peer.digit(digit, now_ms);
            overflow |= self
                .events
                .push(ReceivedEvent::Digit(digit, receipt.clone()))
                .is_err();
        })? {
            return Ok(false);
        }
        if overflow {
            return Err(Error::Write);
        }
        if self.peer.finish_digits() {
            self.event(ReceivedEvent::LegacyDigitBoundary)?;
        }
        self.source_finish = Some(self.inbound.finish().map_err(|_| Error::Write)?);
        Ok(true)
    }

    // The disconnected network owner cannot supply any more data. Only
    // the station's finite converter token may keep the accepted tail alive.
    fn poll_source_terminal(&mut self, now_ms: u64) -> Result<(), Error> {
        if !self.source_dirty && self.source_finish.is_none() {
            return Err(Error::Hangup);
        }
        if self.source_finish.is_none() {
            let receipt = self.signal_receipt(now_ms);
            if !self.start_source_finish(now_ms, &receipt)? {
                return self.io.set_deadline(10_000_000);
            }
        }
        let token = self.source_finish.ok_or(Error::Write)?;
        match self
            .inbound
            .finish_status(token)
            .map_err(|_| Error::Write)?
        {
            FinishState::Pending => self.io.set_deadline(10_000_000),
            FinishState::Drained | FinishState::Cancelled => Err(Error::Hangup),
            FinishState::Failed => Err(Error::Write),
        }
    }

    // Echo retains rejected prefixes. Only the exact ring token can release the
    // selected talker; provider/jitter completion alone is not audible completion.
    fn read_source(&mut self, now_ms: u64) -> Result<bool, Error> {
        for _ in 0..MAX_ASYNC_READS_PER_STEP {
            if !flush_remote_unkey(&mut self.events, &mut self.pending_remote_unkey) {
                return Ok(true);
            }
            let completion = match self.source_finish {
                Some(token) => match self
                    .inbound
                    .finish_status(token)
                    .map_err(|_| Error::Write)?
                {
                    FinishState::Pending => SourceCompletion::Pending,
                    FinishState::Drained => SourceCompletion::Drained,
                    FinishState::Cancelled => SourceCompletion::Cancelled,
                    FinishState::Failed => return Err(Error::Write),
                },
                None => self.source_completion,
            };
            let mut admission_error = None;
            let mut accepted = false;
            let receipt = self.signal_receipt(now_ms);
            let mut selected_epoch = None;
            let inbound = &mut self.inbound;
            let events = &mut self.events;
            let identity = &self.text_identity;
            let meter = &mut self.decoded_meter;
            let source = self.source.as_mut().ok_or(Error::Operation)?;
            let scratch = &mut self.pending_pcm;
            let peer = &mut self.peer;
            let finishing = self.source_finish.is_some();
            let result = self.io.read_source(completion, |input| {
                // Future PCM must not advance detection or its current mute gate
                // while the previous finite burst is still audible.
                if finishing && !matches!(&input, SourceInput::Text { .. }) {
                    if let SourceInput::Audio { start, .. } = &input {
                        self.deferred_source
                            .get_or_insert_with(|| (*start, receipt.clone()));
                    }
                    return 0;
                }
                let credit = match input {
                    SourceInput::Audio {
                        start,
                        samples,
                        concealed,
                    } => {
                        let saved = self
                            .deferred_source
                            .take()
                            .filter(|(position, _)| *position == start);
                        let receipt = saved.as_ref().map_or(&receipt, |(_, r)| r);
                        // The selected-key edge and the first audio offered in this
                        // provider turn share the same original receive authority.
                        selected_epoch.get_or_insert(receipt.epoch);
                        let credit = source.audio(
                            inbound,
                            scratch,
                            Decoded {
                                start,
                                pcm: samples,
                                epoch: receipt.epoch,
                                concealed,
                            },
                            |digit| {
                                peer.digit(digit, now_ms);
                                if events
                                    .push(ReceivedEvent::Digit(digit, receipt.clone()))
                                    .is_err()
                                {
                                    admission_error = Some(Error::Write);
                                }
                            },
                        );
                        if let Ok(n) = credit {
                            meter.accept(
                                self.ingress_graph_generation.load(Ordering::Relaxed),
                                identity.connection,
                                Some(start),
                                now_ms,
                                &samples[..n],
                            );
                            if n < samples.len() {
                                self.deferred_source = Some((start + n as u64, receipt.clone()));
                            }
                        }
                        credit
                    }
                    SourceInput::Gap { start, count } => {
                        meter.discontinuity();
                        source.gap(inbound, start, count, |digit| {
                            peer.digit(digit, now_ms);
                            if events
                                .push(ReceivedEvent::Digit(digit, receipt.clone()))
                                .is_err()
                            {
                                admission_error = Some(Error::Write);
                            }
                        })
                    }
                    SourceInput::Text {
                        sender,
                        body,
                        represented_node_number,
                    } => {
                        let _ = events.push(ReceivedEvent::HumanText(HumanMessage {
                            origin: identity.snapshot(),
                            source: sender.to_owned(),
                            represented_source: (represented_node_number != 0).then(|| {
                                rpt_advanced_core::link::PeerIdentity::parse(
                                    ProtocolId::EchoLink,
                                    &represented_node_number.to_string(),
                                )
                                .expect("positive provider identity")
                            }),
                            audience: TextAudience::Broadcast,
                            body: Arc::from(body),
                        }));
                        return 0;
                    }
                };
                match credit {
                    Ok(count) => {
                        accepted |= count != 0;
                        count
                    }
                    Err(error) => {
                        admission_error = Some(error);
                        0
                    }
                }
            })?;
            if let Some(error) = admission_error {
                return Err(error);
            }
            if completion != SourceCompletion::Pending {
                self.source_finish = None;
                self.source_completion = SourceCompletion::Pending;
                self.source_dirty = false;
                self.decoded_meter.discontinuity();
                source.reset()?;
            }
            self.source_dirty |= accepted;
            if result.closed {
                self.source_terminal = true;
                return Ok(true);
            }
            if let Some(keyed) = result.activity {
                if !keyed && self.inbound.signals().radio_keyed() {
                    self.pending_remote_unkey = Some(receipt.clone());
                }
                let epoch = selected_epoch
                    .or_else(|| self.deferred_source.as_ref().map(|(_, first)| first.epoch))
                    .unwrap_or(receipt.epoch);
                self.inbound.signals().set_radio_keyed_at(keyed, epoch);
                #[cfg(target_os = "linux")]
                self.receive_status.observe(receipt.at, keyed);
            }
            if !flush_remote_unkey(&mut self.events, &mut self.pending_remote_unkey) {
                return Ok(true);
            }
            if result.finish_pending {
                self.start_source_finish(now_ms, &receipt)?;
                return Ok(true);
            }
            if result.progress == 2 {
                return Ok(true);
            }
            if result.progress == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
    /// Execute one bounded iteration; report its first unexpected failure and publish EOF.
    pub fn step(&mut self, now_ms: u64) -> Result<(), Error> {
        #[cfg(test)]
        {
            let mut owner = self.owner_thread.lock().unwrap();
            if owner.is_none() {
                *owner = Some(thread::current().id());
            }
        }
        let result = match self.step_inner(now_ms) {
            Err(Error::RemoteHangup | Error::Hangup)
                if !self.stop.load(Ordering::Acquire)
                    && self.asl_radio.enabled
                    && self.asl_radio.deadline != 0
                    && !self.inbound.signals().ended() =>
            {
                self.begin_asl_tail(self.asl_radio.serial, u64::MAX, true);
                self.poll_asl_tail(now_ms)
            }
            result => result,
        };
        if let Some(observation) = self.io.observe() {
            // Capture the first failing turn before fail()/stop retires the
            // protocol owner. Requested stops remain non-error terminations.
            self.peer_observation.store(observation);
        }
        result.map_err(|error| {
            let error = if self.peer_observation.load().is_some_and(|peer| {
                peer.echo_valid != 0
                    && peer.echo_first_cause == crate::abi::RPTADV_PEER_OBSERVATION_ECHO_REMOTE_BYE
            }) {
                Error::RemoteHangup
            } else {
                error
            };
            self.fail("peer I/O", error);
            error
        })
    }
    fn step_inner(&mut self, now_ms: u64) -> Result<(), Error> {
        if self.stop.load(Ordering::Acquire) {
            return Err(Error::Hangup);
        }
        if self.asl_tail_epoch.is_some() {
            return self.poll_asl_tail(now_ms);
        }
        if self.source_terminal {
            return self.poll_source_terminal(now_ms);
        }
        if let RadioControlState::Negotiating(deadline) = self.radio_control {
            let deadline = deadline
                .unwrap_or_else(|| now_ms.saturating_add(RADIO_CONTROL_NEGOTIATION_TIMEOUT_MS));
            self.radio_control = if now_ms >= deadline {
                RadioControlState::LegacyAllowed
            } else {
                RadioControlState::Negotiating(Some(deadline))
            };
        }
        self.sync_asl_radio()?;
        if self.asl_tail_epoch.is_some() {
            return self.poll_asl_tail(now_ms);
        }
        for _ in 0..64 {
            let Ok((command, station)) = self.commands.pop() else {
                break;
            };
            match command {
                Command::HumanText { sender, body } => {
                    // Chat queue failure is independent of media/session health.
                    if let Err(error) = self.io.send_human_text(&sender, &body) {
                        if self
                            .last_text_failure_ms
                            .is_none_or(|last| now_ms.saturating_sub(last) >= 30_000)
                        {
                            self.last_text_failure_ms = Some(now_ms);
                            log_error(&format!(
                                "rpt_advanced {} peer {}: human-text send rejected: {error:?}",
                                self.local, self.remote
                            ));
                        }
                    }
                }
                Command::Text { text, advisory } => {
                    if self.io.identity().protocol() == ProtocolId::EchoLink
                        && Protocol::parse(text.to_bytes()).is_some()
                    {
                        continue;
                    }
                    let result = self.io.send_text(&text);
                    if !advisory {
                        result?;
                    }
                }
                Command::Redirect {
                    inbound,
                    outbound,
                    ingress_graph_generation,
                    dtmf_muting,
                } => {
                    if self.source_dirty {
                        self.source_completion = SourceCompletion::Cancelled;
                    }
                    self.source_finish = None;
                    self.source_dirty = false;
                    if let Some(source) = &mut self.source {
                        source.reset()?;
                        source.set_muting(dtmf_muting);
                    }
                    self.decoded_meter.discontinuity();
                    self.inbound = inbound;
                    self.pending_input = None;
                    if self.asl_radio.enabled {
                        self.asl_radio.deadline = 0;
                        self.inbound.signals().prepare_asl_receive_fence();
                        self.inbound.signals().set_asl_watchdog(Some(0));
                        self.inbound.signals().set_asl_receive_fenced(true);
                    }
                    self.outbound.redirect(outbound, station)?;
                    self.ingress_graph_generation
                        .store(ingress_graph_generation, Ordering::Release);
                    self.peer.activity(false, now_ms);
                    self.edge = 0;
                    self.query_epoch = None;
                    self.event(ReceivedEvent::Redirected(self.inbound.observer()))?;
                }
            }
        }
        let edge = self.inbound.signals().activity_edge();
        if edge != self.edge {
            self.peer.activity(false, now_ms);
            self.query_epoch = None;
            self.edge = edge;
        }
        if !self.io.source_media() {
            if let Some(epoch) = self.peer.activity(edge & 1 != 0, now_ms) {
                self.query(edge, epoch)?;
            }
        }
        let source_wait = if self.io.source_media() {
            self.read_source(now_ms)?
        } else {
            false
        };
        if self.source_terminal {
            return self.poll_source_terminal(now_ms);
        }
        let read_budget = if self.io.async_owner().is_some() {
            MAX_ASYNC_READS_PER_STEP
        } else {
            1
        };
        for _ in 0..if self.io.source_media() {
            0
        } else {
            read_budget
        } {
            let radio_snapshot = self.sync_asl_radio()?;
            if self.asl_tail_epoch.is_some() {
                return self.poll_asl_tail(now_ms);
            }
            if !flush_remote_unkey(&mut self.events, &mut self.pending_remote_unkey) {
                break;
            }
            self.flush_pending_input(now_ms, radio_snapshot)?;
            if self.pending_input.is_some() || !self.io.ready()? {
                break;
            }
            let mut event = None;
            let mut radio_keyed = None;
            let mut authoritative_pcm = None;
            let mut admission_error = None;
            let radio_control_allowed = matches!(
                self.radio_control,
                RadioControlState::Allowed | RadioControlState::LegacyAllowed
            );
            let receipt = self.signal_receipt(now_ms);
            let inbound = &mut self.inbound;
            let receive_epoch = receipt.epoch;
            let pending_input = &mut self.pending_input;
            let pending_pcm = &mut self.pending_pcm;
            let meter = &mut self.decoded_meter;
            let identity = &self.text_identity;
            let fallback_asl = radio_snapshot.is_none()
                && self.io.identity().protocol()
                    == rpt_advanced_core::link::ProtocolId::AllStarLink;
            let clock = &self.outbound;
            let seen = self.io.read(|input| match input {
                PeerInput::Text(bytes) => event = Some(Event::Text(bytes.into())),
                PeerInput::Digit(digit) => event = Some(Event::Digit(digit)),
                PeerInput::Audio(samples) => {
                    if samples.len() > MAX_PEER_INPUT_SAMPLES {
                        admission_error = Some(Error::InvalidFrame);
                    } else if radio_snapshot.is_some() {
                        pending_pcm[..samples.len()].copy_from_slice(samples);
                        authoritative_pcm = Some(samples.len());
                    } else {
                        match inbound.write_received(samples, receive_epoch) {
                            Ok(accepted) => {
                                let fallback_deadline = if fallback_asl && !samples.is_empty() {
                                    clock
                                        .station_now_ns()
                                        .map(|now| now.saturating_add(ASL_SILENCE_NS))
                                } else {
                                    None
                                };
                                if accepted != 0
                                    && inbound.signals().receive_epoch() == receive_epoch
                                    && let Some(until) = fallback_deadline
                                {
                                    inbound.signals().set_pcm_hold_until(until);
                                }
                                meter.accept(
                                    self.ingress_graph_generation.load(Ordering::Relaxed),
                                    identity.connection,
                                    None,
                                    now_ms,
                                    &samples[..accepted],
                                );
                                if accepted < samples.len() {
                                    pending_pcm[..samples.len()].copy_from_slice(samples);
                                    *pending_input = Some(PendingInput::Audio {
                                        epoch: receive_epoch,
                                        next: accepted,
                                        len: samples.len(),
                                        asl: None,
                                        fallback_deadline,
                                    });
                                }
                            }
                            Err(_) => admission_error = Some(Error::Write),
                        }
                    }
                }
                PeerInput::Gap(samples) => {
                    meter.discontinuity();
                    if radio_snapshot.is_some() {
                        return;
                    }
                    let chunk = samples.min(MAX_PEER_INPUT_SAMPLES) as u64;
                    match inbound.gap(chunk) {
                        Ok(accepted) => {
                            let remaining = samples as u64 - accepted;
                            if remaining != 0 {
                                *pending_input = Some(PendingInput::Gap(remaining));
                            }
                        }
                        Err(_) => admission_error = Some(Error::Write),
                    }
                }
                PeerInput::RadioKey => radio_keyed = Some(true),
                PeerInput::RadioUnkey => radio_keyed = Some(false),
            })?;
            if let Some(error) = admission_error {
                return Err(error);
            }
            if let Some(len) = authoritative_pcm
                && let Some(snapshot) = self.sync_asl_radio()?
                && let Some(pcm) = self.asl_radio.admit(snapshot, len)
            {
                self.inbound.signals().set_asl_receive_fenced(false);
                let epoch = self.inbound.signals().receive_epoch();
                self.pending_input = Some(PendingInput::Audio {
                    next: 0,
                    len,
                    epoch,
                    asl: Some(pcm),
                    fallback_deadline: None,
                });
                self.flush_pending_input(now_ms, Some(snapshot))?;
            }
            if self.asl_tail_epoch.is_some() {
                return self.poll_asl_tail(now_ms);
            }
            if let Some(keyed) = radio_keyed {
                if radio_snapshot.is_none() && (!keyed || radio_control_allowed) {
                    if !keyed && self.inbound.signals().radio_keyed() {
                        self.pending_remote_unkey = Some(receipt.clone());
                    }
                    self.inbound
                        .signals()
                        .set_radio_keyed_at(keyed, receive_epoch);
                    #[cfg(target_os = "linux")]
                    self.receive_status.observe(receipt.at, keyed);
                }
            }
            match event {
                Some(Event::Text(bytes)) => {
                    self.received_text(bytes, receipt)?;
                    self.sync_asl_radio()?;
                    if self.asl_tail_epoch.is_some() {
                        return self.poll_asl_tail(now_ms);
                    }
                }
                Some(Event::Digit(digit)) => {
                    self.peer.digit(digit, now_ms);
                    self.event(ReceivedEvent::Digit(digit, receipt))?;
                }
                _ => (),
            }
            if !seen {
                break;
            }
        }
        if self.pending_remote_unkey.is_none() && self.peer.expire_digit(now_ms) {
            self.event(ReceivedEvent::LegacyDigitBoundary)?;
            if let Some(source) = &mut self.source {
                source.timeout(&self.inbound);
            }
        }
        let deadline = self.outbound.step(&mut self.io, now_ms)?;
        let now = now_ms.saturating_mul(1_000_000);
        let mut after = deadline.map_or(u64::MAX, |deadline| deadline.saturating_sub(now));
        // Space can become available without an activity edge; retry only that
        // backpressure. The media dispatcher wakes ordinary activity changes.
        if self.asl_radio.enabled
            || self.pending_input.is_some()
            || source_wait
            || self.pending_remote_unkey.is_some()
        {
            after = after.min(10_000_000);
        }
        if self.commands.slots() != 0 {
            after = 0;
        }
        if let Some(deadline) = self.peer.deadline_ms() {
            after = after.min(deadline.saturating_sub(now_ms).saturating_mul(1_000_000));
        }
        if let RadioControlState::Negotiating(Some(deadline)) = self.radio_control {
            after = after.min(deadline.saturating_sub(now_ms).saturating_mul(1_000_000));
        }
        // Conversion/control work may have consumed part of the wait already.
        if let Some(epoch) = self.async_epoch {
            let elapsed = epoch.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
            if after != u64::MAX {
                after = after.saturating_sub(elapsed.saturating_sub(now));
            }
        }
        self.io.set_deadline(after)?;
        Ok(())
    }
    /// Request this owner to stop before the next serialized step.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.inbound.signals().end();
    }

    /// Publish the remote cause before publishing termination to control.
    fn fail(&self, cause: &str, error: Error) {
        if error == Error::RemoteHangup && !self.stop.load(Ordering::Acquire) {
            self.remote_hung_up.store(true, Ordering::Release);
        }
        let first = !self.stop.swap(true, Ordering::AcqRel);
        self.inbound.signals().end();
        if first && error != Error::RemoteHangup {
            let detail = self
                .peer_observation
                .load()
                .and_then(|peer| describe_peer_observation(&peer))
                .map_or(String::new(), |text| format!("; {text}"));
            let message = format!(
                "rpt_advanced {} peer {}: unexpected termination during {cause}: {error:?}{detail}",
                self.local, self.remote
            );
            log_error(&message);
        }
    }
}

impl Drop for PeerSession {
    fn drop(&mut self) {
        self.fail("owner release without a stop request", Error::Thread);
    }
}

#[cfg(test)]
pub(crate) mod tests;

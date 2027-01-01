//! Bounded radio-to-control digit handoff and existing linking command policy.

mod mapped;
pub(crate) use mapped::CommandProfile;
pub(super) use mapped::MappedCollector;
pub use mapped::MappedInput;

use crate::{
    audio::{DtmfDetector, DtmfError},
    command::{Command, CommandCollector, DtmfCommandMap, LinkAction},
    dtmf_macro::{CompiledDtmfMacro, DtmfMacroLimits, MacroStep},
    remote_base_command::{RemoteCommand, RemoteDtmfAccess},
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

/// One copied radio event; no borrowed callback memory crosses to control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DigitEvent {
    /// Hardware-timestamped actual digit or NUL timeout tick.
    Digit {
        /// Decoded symbol or timeout marker.
        digit: char,
        /// Captured monotonic timestamp, never dispatcher execution time.
        now_ms: u64,
    },
    /// Actual receive falling edge, distinct from a literal hash digit.
    Unkey {
        /// Captured monotonic timestamp.
        now_ms: u64,
    },
    /// A queue/submission loss invalidates the partial command before further digits.
    Lost,
}

struct DtmfPublisher {
    writer: Producer<DigitEvent>,
    drops: Arc<AtomicU64>,
    last_ms: u64,
    timeout: bool,
    receiving: bool,
}
impl DtmfPublisher {
    fn new(generation: u64) -> (Self, DtmfDispatcher) {
        let (writer, reader) = RingBuffer::new(256);
        let drops = Arc::new(AtomicU64::new(0));
        (
            Self {
                writer,
                drops: drops.clone(),
                last_ms: 0,
                timeout: false,
                receiving: false,
            },
            DtmfDispatcher {
                reader,
                drops,
                reported: 0,
                generation,
            },
        )
    }
    fn queue(&mut self, digit: char, now_ms: u64) {
        self.publish(DigitEvent::Digit { digit, now_ms });
    }
    fn publish(&mut self, event: DigitEvent) {
        if self.writer.push(event).is_err() {
            self.drops.fetch_add(1, Ordering::Release);
        }
    }
    fn decoded(&mut self, digit: char, now_ms: u64) {
        self.queue(digit, now_ms);
        self.last_ms = now_ms;
        self.timeout = true;
    }
    fn finish_frame(&mut self, receiving: bool, now_ms: u64, emitted: bool) {
        if !emitted && self.timeout && now_ms.saturating_sub(self.last_ms) >= 3000 {
            self.queue('\0', now_ms);
            self.timeout = false;
        }
        if self.receiving && !receiving {
            self.publish(DigitEvent::Unkey { now_ms });
            self.timeout = false;
        }
        self.receiving = receiving;
    }
}

/// Preallocated copy of RF samples for the adjusted detector branch.
struct DetectorInputGain {
    multiplier: f32,
    scratch: Box<[f32]>,
}

/// Receive-private detector and bounded SPSC producer. Construct before audio starts.
pub struct DtmfWorker {
    detector: DtmfDetector,
    publisher: DtmfPublisher,
    input_gain: Option<DetectorInputGain>,
    receive_mute: Option<Arc<AtomicU64>>,
}
impl DtmfWorker {
    /// Allocate the fixed 256-event queue and return its separate control consumer.
    pub fn new(generation: u64, muting: bool) -> Result<(Self, DtmfDispatcher), DtmfError> {
        let (publisher, dispatcher) = DtmfPublisher::new(generation);
        Ok((
            Self {
                detector: DtmfDetector::new(muting)?,
                publisher,
                input_gain: None,
                receive_mute: None,
            },
            dispatcher,
        ))
    }
    /// Prepare the RF detector branch before the receive callback owns it.
    pub(super) fn set_input_gain(&mut self, gain_db: f64, receive_maximum: usize) {
        self.input_gain = (gain_db != 0.0).then(|| DetectorInputGain {
            multiplier: 10_f64.powf(gain_db / 20.0) as f32,
            scratch: vec![0.0; receive_maximum.max(1)].into_boxed_slice(),
        });
    }

    pub(super) fn bind_receive_mute(&mut self, gate: Arc<AtomicU64>) {
        self.receive_mute = Some(gate);
    }
    /// Decode every digit completion and publish without allocation, submission, or locks.
    pub fn process(&mut self, receiving: bool, audio: &mut [f32], now_ms: u64) {
        let mut emitted = false;
        let mut publish = |digit| {
            self.publisher.decoded(digit, now_ms);
            emitted = true;
        };
        if let Some(gain) = &mut self.input_gain
            && receiving
        {
            for original in audio.chunks_mut(gain.scratch.len()) {
                let adjusted = &mut gain.scratch[..original.len()];
                for (sample, adjusted) in original.iter().zip(adjusted.iter_mut()) {
                    *adjusted = *sample * gain.multiplier;
                }
                self.detector.process(true, adjusted, &mut publish);
                // The detector's only PCM write is to mute a sample. Keep every
                // other sample at the original programme level.
                for (sample, adjusted) in original.iter_mut().zip(adjusted.iter()) {
                    if *adjusted == 0.0 && *sample * gain.multiplier != 0.0 {
                        *sample = 0.0;
                    }
                }
            }
        } else {
            self.detector.process(receiving, audio, publish);
        }
        self.publisher.finish_frame(receiving, now_ms, emitted);
        if self.receive_epoch() & 1 != 0 {
            audio.fill(0.0);
        }
    }

    /// Snapshot the local operational gate for this receive callback.
    pub fn receive_epoch(&self) -> u64 {
        self.receive_mute
            .as_ref()
            .map_or(0, |g| g.load(Ordering::Acquire))
    }
    /// Current receive-side muting state for the delayed PCM consumer.
    #[must_use]
    pub fn suppressing(&self) -> bool {
        self.detector.suppressing()
    }
}

/// Non-audio consumer of one generation's fixed SPSC endpoints. It invalidates queued
/// prefixes after overflow; no other generation can publish into this queue.
pub struct DtmfDispatcher {
    reader: Consumer<DigitEvent>,
    drops: Arc<AtomicU64>,
    reported: u64,
    generation: u64,
}
impl DtmfDispatcher {
    /// Discard the observed prefix after control admission was suppressed or lost.
    pub fn discard(&mut self) {
        let queued = self.reader.slots();
        for _ in 0..queued {
            let _ = self.reader.pop();
        }
        self.reported = self.drops.load(Ordering::Acquire);
    }
    pub(super) fn generation(&self) -> u64 {
        self.generation
    }
    /// Take one current-generation event; overflow discards the observed queued prefix.
    pub fn next(&mut self, current_generation: u64) -> Option<DigitEvent> {
        let dropped = self.drops.load(Ordering::Acquire);
        if self.generation != current_generation {
            let queued = self.reader.slots();
            for _ in 0..queued {
                let _ = self.reader.pop();
            }
            self.reported = dropped;
            return None;
        }
        if dropped != self.reported {
            let queued = self.reader.slots();
            for _ in 0..queued {
                let _ = self.reader.pop();
            }
            self.reported = dropped;
            return Some(DigitEvent::Lost);
        }
        self.reader.pop().ok()
    }
    /// Cumulative radio-event drops; read outside audio for diagnostics.
    pub fn dropped(&self) -> u64 {
        self.drops.load(Ordering::Acquire)
    }
    /// Current bounded queue occupancy.
    pub fn queued(&self) -> usize {
        self.reader.slots()
    }
}

/// Existing linking operation, optionally forwarding one digit to a selected direct peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigitOperation {
    /// Typed linking command and resolved destination (`0` means the last named peer).
    pub command: Command,
    /// Remote-command symbol, absent for ordinary link operations.
    pub digit: Option<char>,
    /// Typed rig payload; never stored in the link-destination field.
    pub remote: Option<RemoteCommand>,
    /// Exact originating peer; absent for the existing local/CLI path.
    pub reply: Option<crate::link::PeerReply>,
    /// Claimed source label for relayed commands; never an authorization identity.
    pub origin: Option<String>,
    pub(crate) admin_authorized: bool,
    pub(super) link_type: Option<crate::link::ProtocolId>,
    pub(super) macro_permit: Option<MacroPermit>,
    pub(super) action_permit: Option<ActionPermit>,
}

/// Retain the source's live grant and the generation across deferred domain work.
#[derive(Clone)]
pub struct ActionPermit {
    pub(super) source: crate::command_language::CommandSource,
    pub(super) receiver: bool,
    pub(super) rf_response: bool,
    pub(super) generation: Arc<super::GenerationWork>,
    pub(super) grant: Option<Arc<AtomicU64>>,
    pub(super) reply: Option<crate::link::PeerReply>,
    pub(super) deadline: Option<u64>,
}
impl ActionPermit {
    /// This action was authorized by a local RF command, not a private or management caller.
    pub fn rf_operator(&self) -> bool {
        self.rf_response && self.reply.is_none()
    }

    /// Exact telephone command source, or absent for a local receiver command.
    pub fn phone_reply(&self) -> Option<&crate::link::PeerReply> {
        self.reply
            .as_ref()
            .filter(|reply| reply.phone_source().is_some())
    }

    /// Recheck the generation, caller, deadline and any actual-source grant prior to submission.
    pub fn current(&self, now: Option<u64>) -> bool {
        self.reply.as_ref().is_none_or(|r| !r.ended())
            && self.generation.is_current()
            && self.grant.as_ref().is_none_or(|g| {
                let expiry = g.load(Ordering::Acquire);
                expiry != 0 && now.is_none_or(|t| t < expiry)
            })
            && self.deadline.is_none_or(|d| now.is_none_or(|t| t <= d))
    }
}
impl PartialEq for ActionPermit {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.generation, &other.generation)
    }
}
impl Eq for ActionPermit {}
impl std::fmt::Debug for ActionPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ActionPermit")
    }
}
/// Shared cancellation follows copied operations into ordinary dispatch queues.
#[derive(Clone, Debug)]
pub(super) struct MacroPermit {
    active: Arc<AtomicBool>,
    protected: bool,
    deadline_ms: u64,
}
impl PartialEq for MacroPermit {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.active, &other.active)
    }
}
impl Eq for MacroPermit {}
impl MacroPermit {
    pub(super) fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
    pub(super) fn current_at(&self, now_ms: u64) -> bool {
        self.active() && now_ms <= self.deadline_ms
    }
}

struct ActiveDtmfMacro {
    definition: usize,
    next: usize,
    due_ms: u64,
}

/// Bounded local keypad capture; only actual receiver unkey completes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PadTestResult {
    /// First 127 ASCII keypad symbols.
    pub digits: String,
    /// Additional symbols were discarded.
    pub overflowed: bool,
}

/// Control-side interpretation; media and directory work stay outside collection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DigitOutcome {
    /// A completed registry-bound candidate, still subject to exact-source admission.
    Mapped(MappedInput),
    /// Source-only failure notice; expansion and credential digits are never included.
    MacroStopped {
        /// Exact originating connection, absent only for the local RF source.
        reply: Option<crate::link::PeerReply>,
    },
    /// Complete operation or one digit for a selected remote.
    Operation(DigitOperation),
    /// Incomplete destination to select only if the directory recognizes it exactly.
    RemoteCandidate(DigitOperation),
    /// Local keypad report after actual unkey.
    PadTest(PadTestResult),
    /// Idle addressed peer digit eligible for configured local-TX regeneration.
    Regenerate(char),
    /// Received signaling fenced to its original connection and mute epoch.
    ReceivedDigit(char, crate::link::RegenerationOrigin),
}

impl DigitOperation {
    /// Explicit RF operator authority carried from command admission.
    pub fn rf_operator(&self) -> bool {
        self.reply.is_none()
            && self
                .action_permit
                .as_ref()
                .is_some_and(ActionPermit::rf_operator)
    }

    /// A missing peer return path represents RF only for actual receiver-origin controls.
    pub fn receiver_source(&self) -> bool {
        self.reply.is_none() && self.action_permit.as_ref().is_none_or(|p| p.receiver)
    }
    /// Preserve voice responses only for an actual ingress.
    pub fn audible_source(&self) -> bool {
        self.reply.is_some() || self.receiver_source()
    }

    /// Construct a non-administrative typed operation for trusted control interfaces.
    pub fn new(command: Command, digit: Option<char>) -> Self {
        Self {
            command,
            digit,
            remote: None,
            reply: None,
            origin: None,
            admin_authorized: false,
            link_type: None,
            macro_permit: None,
            action_permit: None,
        }
    }
}

/// A validated, zeroizing credential pair shared by independent source collectors.
pub(super) struct AdminCodes {
    unlock: zeroize::Zeroizing<String>,
    lock: zeroize::Zeroizing<String>,
}
impl AdminCodes {
    pub(super) fn checked(unlock: &str, lock: &str) -> Option<Arc<Self>> {
        (valid_hash(unlock) && valid_hash(lock)).then(|| {
            Arc::new(Self {
                unlock: zeroize::Zeroizing::new(unlock.to_owned()),
                lock: zeroize::Zeroizing::new(lock.to_owned()),
            })
        })
    }
}

/// A symbol received while its collector awaits directory verification.
pub struct HeldDigit {
    digit: Option<char>,
    received_at_ms: u64,
    /// Original mute epoch for an idle digit that remains eligible for regeneration.
    pub regeneration: Option<crate::link::RegenerationOrigin>,
}
impl HeldDigit {
    fn capture(
        event: DigitEvent,
        regeneration: Option<crate::link::RegenerationOrigin>,
    ) -> Option<Self> {
        let (digit, received_at_ms) = match event {
            DigitEvent::Digit { digit, now_ms } => (Some(digit), now_ms),
            DigitEvent::Unkey { now_ms } => (None, now_ms),
            DigitEvent::Lost => return None,
        };
        Some(Self {
            digit,
            received_at_ms,
            regeneration,
        })
    }

    /// Monotonic receipt time of the original digit or unkey.
    pub fn received_at_ms(&self) -> u64 {
        self.received_at_ms
    }

    pub(super) fn event(&self) -> DigitEvent {
        let now_ms = self.received_at_ms;
        match self.digit {
            Some(digit) => DigitEvent::Digit { digit, now_ms },
            None => DigitEvent::Unkey { now_ms },
        }
    }
}
impl Drop for HeldDigit {
    fn drop(&mut self) {
        if let Some(digit) = &mut self.digit {
            zeroize::Zeroize::zeroize(digit);
        }
    }
}
struct SelectionInput {
    owner: std::sync::Weak<()>,
    buffered: Vec<HeldDigit>,
}

/// Serialized command collection; authorization/peer availability stays with link control.
pub struct DtmfCommands {
    selection: Option<SelectionInput>,
    mapped: Option<MappedCollector>,
    map: DtmfCommandMap,
    collector: CommandCollector,
    last_node: String,
    remote: String,
    peer_source: bool,
    pad: Option<PadTestResult>,
    digit_deadline: Option<u64>,
    admin_codes: Option<Arc<AdminCodes>>,
    admin_timeout_ms: u64,
    admin_until_ms: Arc<AtomicU64>,
    radio_present: bool,
    remote_access: RemoteDtmfAccess,
    macros: Arc<Vec<CompiledDtmfMacro>>,
    macro_limits: DtmfMacroLimits,
    active_macro: Option<ActiveDtmfMacro>,
    macro_permit: Option<MacroPermit>,
    macro_stopped: bool,
}
impl DtmfCommands {
    pub(super) fn begin_selection(&mut self) -> Option<Arc<()>> {
        if self.waiting_selection() {
            return None;
        }
        let ticket = Arc::new(());
        self.selection = Some(SelectionInput {
            owner: Arc::downgrade(&ticket),
            buffered: Vec::new(),
        });
        Some(ticket)
    }
    fn waiting_selection(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|s| s.owner.strong_count() != 0)
    }
    pub(super) fn owns_selection(&self, ticket: &Arc<()>) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|s| std::ptr::eq(s.owner.as_ptr(), Arc::as_ptr(ticket)))
    }
    pub(super) fn finish_selection(&mut self, ticket: &Arc<()>) -> Option<Vec<HeldDigit>> {
        self.owns_selection(ticket)
            .then(|| self.selection.take().unwrap().buffered)
    }
    pub(super) fn hold_selection_input(
        &mut self,
        event: DigitEvent,
        regeneration: Option<crate::link::RegenerationOrigin>,
    ) -> bool {
        if !self.waiting_selection() {
            self.selection = None;
            return false;
        }
        let pending = self.selection.as_mut().unwrap();
        // Reserve once before storing any digit so reallocations cannot leave old symbols behind.
        const MAX_HELD: usize = 256;
        if let Some(held) = HeldDigit::capture(event, regeneration)
            && pending.buffered.len() < MAX_HELD
            && (pending.buffered.capacity() != 0
                || pending.buffered.try_reserve_exact(MAX_HELD).is_ok())
        {
            pending.buffered.push(held);
        } else {
            self.selection = None;
            self.feed(DigitEvent::Lost);
        }
        true
    }
    /// Create independent collection and authorization state with the same resolved policy.
    pub(super) fn for_source(&self, phone: Option<crate::link::PeerReply>) -> Self {
        let mut commands = Self::new(self.map.clone());
        commands.peer_source = true;
        commands.mapped = self
            .mapped
            .as_ref()
            .map(|m| MappedCollector::new(m.profile.clone(), m.generation).with_phone(phone));
        commands.remote_access = self.remote_access;
        commands.radio_present = self.radio_present;
        commands.admin_codes.clone_from(&self.admin_codes);
        commands.admin_timeout_ms = self.admin_timeout_ms;
        commands.macros = self.macros.clone();
        commands.macro_limits = self.macro_limits;
        commands
    }
    /// Start with the resolved current command map.
    pub fn new(map: DtmfCommandMap) -> Self {
        let collector = map.collector();
        Self {
            selection: None,
            mapped: None,
            map,
            collector,
            last_node: String::new(),
            remote: String::new(),
            peer_source: false,
            pad: None,
            digit_deadline: None,
            admin_codes: None,
            admin_timeout_ms: 300_000,
            admin_until_ms: Arc::new(AtomicU64::new(0)),
            remote_access: RemoteDtmfAccess::Disabled,
            radio_present: false,
            macros: Arc::new(Vec::new()),
            macro_limits: DtmfMacroLimits::default(),
            active_macro: None,
            macro_permit: None,
            macro_stopped: false,
        }
    }
    pub(super) fn install_profile(&mut self, profile: Arc<CommandProfile>, generation: u64) {
        self.cancel_macro();
        self.selection = None;
        self.mapped = Some(MappedCollector::new(profile, generation));
    }
    pub(super) fn profile(&self) -> Option<&Arc<CommandProfile>> {
        self.mapped.as_ref().map(|m| &m.profile)
    }
    pub(super) fn collector_pin(&self) -> Option<Arc<()>> {
        self.mapped.as_ref().map(|c| c.pin())
    }

    pub(super) fn apply_admin(&mut self, unlock: bool, code: Option<&str>, now_ms: u64) -> bool {
        if !unlock && code.is_none() {
            self.admin_until_ms.store(0, Ordering::Release);
            return true;
        }
        let valid = code.is_some_and(|code| self.verify_admin(unlock, code));
        if valid || unlock {
            self.admin_until_ms.store(
                if valid && unlock {
                    now_ms.saturating_add(self.admin_timeout_ms)
                } else {
                    0
                },
                Ordering::Release,
            );
        }
        valid
    }
    pub(super) fn node_operand(&mut self, target: &str, dtmf: bool) -> Option<String> {
        if dtmf && target == "0" {
            return (!self.last_node.is_empty()).then(|| self.last_node.clone());
        }
        if dtmf {
            self.last_node = target.to_owned();
        }
        Some(target.to_owned())
    }
    pub(super) fn start_pad(&mut self) {
        self.pad = Some(PadTestResult {
            digits: String::with_capacity(127),
            overflowed: false,
        });
    }
    pub(super) fn radio_enabled(&self) -> bool {
        self.radio_present
    }
    /// Borrow the final remapped command namespace during candidate preparation.
    #[cfg(test)]
    pub(crate) fn command_map(&self) -> &DtmfCommandMap {
        &self.map
    }

    /// Publish precompiled direct triggers on control; old queued invocations are revoked.
    pub fn configure_macros(
        &mut self,
        macros: Vec<CompiledDtmfMacro>,
        limits: DtmfMacroLimits,
    ) -> Result<(), crate::command::CommandMapError> {
        let triggers = macros
            .iter()
            .map(|definition| {
                definition
                    .trigger
                    .strip_prefix('*')
                    .map(str::to_owned)
                    .ok_or(crate::command::CommandMapError::InvalidPrefix)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let map = self.map.with_macro_triggers(triggers)?;
        self.cancel_macro();
        self.map = map;
        self.collector = self.map.collector();
        self.macros = Arc::new(macros);
        self.macro_limits = limits;
        Ok(())
    }

    /// Explicitly cancel this source's expansion and every queued copy of its work.
    pub fn cancel_macro(&mut self) {
        self.active_macro = None;
        if let Some(permit) = self.macro_permit.take() {
            permit.active.store(false, Ordering::Release);
        }
    }
    pub(super) fn take_macro_stopped(&mut self) -> Option<DigitOutcome> {
        std::mem::take(&mut self.macro_stopped)
            .then_some(DigitOutcome::MacroStopped { reply: None })
    }

    /// Recheck cancellation, elapsed bounds and the exact live source grant at dispatch.
    pub(crate) fn macro_operation_current(
        &mut self,
        operation: &DigitOperation,
        now_ms: u64,
    ) -> bool {
        operation.macro_permit.as_ref().is_none_or(|permit| {
            self.macro_permit
                .as_ref()
                .is_some_and(|current| current == permit)
                && permit.current_at(now_ms)
                && (!permit.protected || self.admin_unlocked(now_ms))
        })
    }

    pub(super) fn grant_deadline(&self) -> Arc<AtomicU64> {
        self.admin_until_ms.clone()
    }
    pub(super) fn admin_unlocked(&mut self, now_ms: u64) -> bool {
        if now_ms >= self.admin_until_ms.load(Ordering::Acquire) {
            self.admin_until_ms.store(0, Ordering::Release);
        }
        self.admin_until_ms.load(Ordering::Acquire) != 0
    }

    /// Advance at most one complete command without sleeping the serialized control owner.
    pub fn advance_macro(&mut self, now_ms: u64) -> Option<DigitOperation> {
        let permit = self.macro_permit.clone()?;
        if !permit.current_at(now_ms) {
            self.macro_stopped = self.active_macro.is_some();
            self.cancel_macro();
            return None;
        }
        loop {
            let active = self.active_macro.as_mut()?;
            if now_ms < active.due_ms {
                return None;
            }
            let definition = &self.macros[active.definition];
            let protected = definition.protected;
            let Some(step) = definition.steps.get(active.next).cloned() else {
                self.active_macro = None;
                return None;
            };
            active.next += 1;
            match step {
                MacroStep::SelectTarget(_) => continue, // Compiler permits only this node.
                MacroStep::Pause(duration) => {
                    active.due_ms = active.due_ms.saturating_add(duration);
                    continue;
                }
                MacroStep::Command(text) => {
                    active.due_ms = now_ms;
                    if protected && !self.admin_unlocked(now_ms) {
                        self.macro_stopped = true;
                        self.cancel_macro();
                        return None;
                    }
                    if self.map.mappings().iter().any(|mapping| {
                        mapping.action == LinkAction::AdminLock && mapping.digits == text
                    }) {
                        self.admin_until_ms.store(0, Ordering::Release);
                        return None;
                    }
                    let Some(mut operation) = self.complete_command(&text, now_ms, false) else {
                        self.macro_stopped = true;
                        self.cancel_macro();
                        return None;
                    };
                    operation.macro_permit = Some(permit);
                    return Some(operation);
                }
            }
        }
    }
    pub(super) fn configure_radio_owner(
        &mut self,
        owner: Option<&crate::remote_base_command::RemoteCommandConfiguration>,
    ) -> Result<(), crate::command::CommandMapError> {
        let (prefix, access) = owner.map_or(("", RemoteDtmfAccess::Disabled), |radio| {
            (radio.prefix.as_str(), radio.access)
        });
        self.configure_remote(prefix, access)?;
        self.radio_present = owner.is_some();
        Ok(())
    }
    /// Atomically install the enabled rig's family and mutation policy. An empty
    /// prefix removes the family; invalid mappings leave the current collector intact.
    pub fn configure_remote(
        &mut self,
        prefix: &str,
        access: RemoteDtmfAccess,
    ) -> Result<(), crate::command::CommandMapError> {
        let mut mappings = self.map.mappings().to_vec();
        if let Some(mapping) = mappings
            .iter_mut()
            .find(|m| m.action == LinkAction::RemoteBase)
        {
            mapping.digits = prefix.into();
        } else {
            mappings.push(crate::command::CommandMapping::new(
                prefix,
                LinkAction::RemoteBase,
            ));
        }
        let map = DtmfCommandMap::new(mappings)?.with_macro_triggers(
            self.macros
                .iter()
                .map(|definition| definition.trigger[1..].into())
                .collect(),
        )?;
        self.cancel_macro();
        self.collector = map.collector();
        self.map = map;
        self.remote_access = access;
        self.radio_present = !prefix.is_empty();
        Ok(())
    }
    /// Install hashed DTMF credentials on control; administration stays unavailable unless both
    /// credential digests are valid Argon2id PHC strings.
    pub fn configure_admin(&mut self, unlock_hash: &str, lock_hash: &str, timeout_ms: u64) {
        self.bind_admin(AdminCodes::checked(unlock_hash, lock_hash), timeout_ms);
    }

    pub(super) fn bind_admin(&mut self, codes: Option<Arc<AdminCodes>>, timeout_ms: u64) {
        self.cancel_macro();
        self.admin_codes = codes.filter(|_| timeout_ms > 0);
        self.admin_timeout_ms = timeout_ms;
        self.admin_until_ms.store(0, Ordering::Release);
    }
    /// Select an independently authorized direct peer after the link owner validates it.
    pub fn select_remote(&mut self, remote: &str) {
        self.remote = remote.into();
        self.collector = self.map.collector();
    }
    /// Clear selection when its peer disconnects or a scheduled route is withdrawn.
    pub fn disconnect(&mut self, remote: &str) {
        if self.remote == remote {
            self.remote.clear();
        }
    }
    /// Interpret copied events on control. Call `Lost` also after control submission rejection.
    pub fn feed(&mut self, event: DigitEvent) -> Option<DigitOutcome> {
        if event == DigitEvent::Lost {
            self.selection = None;
        }
        if self.mapped.is_some() && self.pad.is_none() && self.remote.is_empty() {
            let grant = self.admin_unlocked(match event {
                DigitEvent::Digit { now_ms, .. } | DigitEvent::Unkey { now_ms } => now_ms,
                DigitEvent::Lost => 0,
            });
            let collector = self.mapped.as_mut()?;
            return if self.peer_source {
                collector.feed(event, grant)
            } else {
                collector.feed_receiver(event, grant)
            };
        }
        if matches!(event, DigitEvent::Lost | DigitEvent::Digit { digit: '0'..='9' | 'A'..='D' | '*' | '#', .. })
        {
            self.cancel_macro();
            self.macro_stopped = false;
        }
        self.digit_deadline = match event {
            DigitEvent::Digit { digit, now_ms } if "0123456789ABCD*".contains(digit) => {
                Some(now_ms.saturating_add(3000))
            }
            _ => None,
        };
        if event == DigitEvent::Lost {
            self.collector = self.map.collector();
            self.pad = None;
            return None;
        }
        if let Some(pad) = self.pad.as_mut() {
            match event {
                DigitEvent::Unkey { .. } => return self.pad.take().map(DigitOutcome::PadTest),
                DigitEvent::Digit { digit, .. } if "0123456789ABCD*#".contains(digit) => {
                    if pad.digits.len() < 127 {
                        pad.digits.push(digit);
                    } else {
                        pad.overflowed = true;
                    }
                }
                _ => {}
            }
            return None;
        }
        // Ordinary commands still terminate on unkey; selected remote mode does not.
        let (digit, now_ms) = match event {
            DigitEvent::Digit { digit, now_ms } => (digit, now_ms),
            DigitEvent::Unkey { now_ms } if self.remote.is_empty() => ('#', now_ms),
            _ => return None,
        };
        if !self.remote.is_empty() {
            if digit == '#' {
                self.remote.clear();
                return None;
            }
            return "0123456789ABCD*".contains(digit).then(|| {
                DigitOutcome::Operation(DigitOperation {
                    command: Command {
                        action: LinkAction::Command,
                        node: self.remote.clone(),
                    },
                    digit: Some(digit),
                    remote: None,
                    reply: None,
                    origin: None,
                    admin_authorized: false,
                    link_type: None,
                    macro_permit: None,
                    action_permit: None,
                })
            });
        }
        if now_ms >= self.admin_until_ms.load(Ordering::Acquire) {
            self.admin_until_ms.store(0, Ordering::Release);
        }
        if self.peer_source
            && !self.collector.active()
            && digit != '*'
            && "0123456789ABCD#".contains(digit)
            && matches!(event, DigitEvent::Digit { .. })
        {
            return Some(DigitOutcome::Regenerate(digit));
        }
        let Some(text) = self.collector.feed(digit, now_ms) else {
            return self
                .collector
                .remote_candidate()
                .filter(|node| node.len() < 64)
                .map(|node| {
                    DigitOutcome::RemoteCandidate(DigitOperation::new(
                        Command {
                            action: LinkAction::Command,
                            node,
                        },
                        None,
                    ))
                });
        };
        if let Some(index) = self
            .macros
            .iter()
            .position(|definition| definition.trigger[1..] == text)
        {
            if !self.macros[index].protected || self.admin_unlocked(now_ms) {
                self.active_macro = Some(ActiveDtmfMacro {
                    definition: index,
                    next: 0,
                    due_ms: now_ms,
                });
                self.macro_permit = Some(MacroPermit {
                    active: Arc::new(AtomicBool::new(true)),
                    protected: self.macros[index].protected,
                    deadline_ms: now_ms.saturating_add(self.macro_limits.max_duration_ms),
                });
            } else {
                return Some(DigitOutcome::MacroStopped { reply: None });
            }
            return None;
        }
        self.complete_command(&text, now_ms, true)
            .map(DigitOutcome::Operation)
    }

    /// Shared typed preparation; expansions cannot enter credential or interactive branches.
    fn complete_command(&mut self, text: &str, now_ms: u64, human: bool) -> Option<DigitOperation> {
        self.admin_unlocked(now_ms);
        if let Some(remote) = self.map.parse_remote(text) {
            let authorized = self.admin_until_ms.load(Ordering::Acquire) != 0;
            if !self.remote_authorized(remote.administrative(), authorized, now_ms) {
                return None;
            }
            let mut operation = DigitOperation::new(
                Command {
                    action: LinkAction::RemoteBase,
                    node: String::new(),
                },
                None,
            );
            operation.remote = Some(remote);
            operation.admin_authorized = authorized;
            return Some(operation);
        }
        let mut command = self.map.parse(text)?;
        if matches!(command.action, LinkAction::Message | LinkAction::SiteStatus) {
            // The command map already requires a nonempty argument for these actions.
            return crate::config::message_selector_valid(&command.node)
                .then(|| DigitOperation::new(command, None));
        }
        let mut admin_authorized = false;
        if command.node.len() >= 64 {
            return None;
        }
        match command.action {
            LinkAction::PadTest => {
                if human && !self.peer_source {
                    self.pad = Some(PadTestResult {
                        digits: String::with_capacity(127),
                        overflowed: false,
                    });
                }
                return None;
            }
            LinkAction::AdminUnlock => {
                if !human {
                    return None;
                }
                self.admin_until_ms.store(
                    if self.verify_admin(true, &command.node) {
                        now_ms.saturating_add(self.admin_timeout_ms)
                    } else {
                        0
                    },
                    Ordering::Release,
                );
                return None;
            }
            LinkAction::AdminLock => {
                if !human {
                    return None;
                }
                if self.verify_admin(false, &command.node) {
                    self.admin_until_ms.store(0, Ordering::Release);
                }
                return None;
            }
            LinkAction::ParrotEnable | LinkAction::ParrotDisable | LinkAction::EchoTelemetry => {
                if self.admin_until_ms.load(Ordering::Acquire) == 0 {
                    return None;
                }
                admin_authorized = true;
            }
            _ => {}
        }
        if command.node == "0" {
            if self.last_node.is_empty() {
                return None;
            }
            command.node = self.last_node.clone();
        }
        if human && !command.node.is_empty() {
            self.last_node.clone_from(&command.node);
        }
        Some(DigitOperation {
            command,
            digit: None,
            remote: None,
            reply: None,
            origin: None,
            admin_authorized,
            link_type: None,
            macro_permit: None,
            action_permit: None,
        })
    }

    /// Preserve commands, selected/remembered destinations, and live administrative grants.
    pub(super) fn retains_state(&self, now_ms: u64) -> bool {
        self.waiting_selection()
            || self.mapped.as_ref().is_some_and(MappedCollector::pending)
            || self.collector.active()
            || self.active_macro.is_some()
            || self
                .macro_permit
                .as_ref()
                .is_some_and(|permit| Arc::strong_count(&permit.active) > 1)
            || !self.remote.is_empty()
            || !self.last_node.is_empty()
            || self.pad.is_some()
            || now_ms < self.admin_until_ms.load(Ordering::Acquire)
    }
    pub(super) fn collecting_input(&self) -> bool {
        self.mapped
            .as_ref()
            .map_or_else(|| self.collector.active(), MappedCollector::active)
    }
    pub(super) fn remote_collecting(&self) -> bool {
        self.mapped
            .as_ref()
            .is_some_and(MappedCollector::peer_unkey)
            || self.collector.active() && self.collector.remote_family()
    }
    /// Expire only this origin's pending command, without ending remote selection.
    pub(super) fn expire(&mut self, now_ms: u64) -> Option<DigitOutcome> {
        if self.waiting_selection() {
            return None;
        }
        if self.mapped.as_ref().is_some_and(MappedCollector::active) {
            return self.feed(DigitEvent::Digit {
                digit: '\0',
                now_ms,
            });
        }
        if self
            .digit_deadline
            .is_some_and(|deadline| now_ms >= deadline)
        {
            self.feed(DigitEvent::Digit {
                digit: '\0',
                now_ms,
            })
        } else {
            None
        }
    }

    /// Check the one DTMF grant before an administrative action is applied.
    pub(crate) fn consume_administrative_authorization(
        &mut self,
        authorized: bool,
        now_ms: u64,
    ) -> bool {
        let authorized = authorized
            && self.admin_until_ms.load(Ordering::Acquire) != 0
            && now_ms < self.admin_until_ms.load(Ordering::Acquire);
        if !authorized && now_ms >= self.admin_until_ms.load(Ordering::Acquire) {
            self.admin_until_ms.store(0, Ordering::Release);
        }
        authorized
    }

    /// Recheck a queued rig request against its exact source's current grant.
    pub(crate) fn remote_authorized(
        &mut self,
        administrative: bool,
        authorized: bool,
        now_ms: u64,
    ) -> bool {
        !administrative
            || match self.remote_access {
                RemoteDtmfAccess::Open => true,
                RemoteDtmfAccess::Locked => {
                    self.consume_administrative_authorization(authorized, now_ms)
                }
                RemoteDtmfAccess::Disabled => false,
            }
    }

    /// Renew the source grant only after a successful administrative completion.
    pub(crate) fn confirm_administrative_action(&mut self, now_ms: u64) {
        if self.admin_until_ms.load(Ordering::Acquire) != 0
            && now_ms < self.admin_until_ms.load(Ordering::Acquire)
        {
            self.admin_until_ms.store(
                now_ms.saturating_add(self.admin_timeout_ms),
                Ordering::Release,
            );
        }
    }

    fn verify_admin(&self, unlock: bool, code: &str) -> bool {
        self.admin_codes
            .as_ref()
            .is_some_and(|pair| verify_hash(if unlock { &pair.unlock } else { &pair.lock }, code))
    }
}

impl Drop for DtmfCommands {
    fn drop(&mut self) {
        self.admin_until_ms.store(0, Ordering::Release);
        self.cancel_macro();
    }
}

fn valid_hash(value: &str) -> bool {
    use argon2::password_hash::PasswordHash;
    PasswordHash::new(value).is_ok_and(|hash| hash.algorithm.as_str() == "argon2id")
}

fn verify_hash(hash: &str, code: &str) -> bool {
    use argon2::{Argon2, PasswordVerifier, password_hash::PasswordHash};
    PasswordHash::new(hash).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(code.as_bytes(), &parsed)
            .is_ok()
    })
}

#[cfg(test)]
#[path = "dtmf_tests.rs"]
mod tests;

#[cfg(test)]
pub(crate) use tests::refuse_test_selection_allocation;

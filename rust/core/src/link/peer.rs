//! Serialized peer control state; audio edges arrive through the owner boundary.
use super::{AdmissionError, decimal_identity, identity, valid_digit};

/// Per-peer keyed-source epochs and completed-digit deadlines.
pub struct Peer {
    direct: String,
    source: String,
    active: bool,
    epoch: u64,
    sent: Option<u64>,
    requester: String,
    responded: bool,
    next_query: u64,
    digit_deadline: Option<u64>,
}

impl Peer {
    /// Construct state for a direct decimal ASL identity.
    pub fn new(direct: &str) -> Result<Self, AdmissionError> {
        if !decimal_identity(direct) {
            return Err(AdmissionError::Identity);
        }
        Ok(Self {
            direct: direct.into(),
            source: direct.into(),
            active: false,
            epoch: 0,
            sent: None,
            requester: String::new(),
            responded: false,
            next_query: 0,
            digit_deadline: None,
        })
    }
    /// Advance receive activity; return a new query epoch at an edge or each second.
    pub fn activity(&mut self, active: bool, now_ms: u64) -> Option<u64> {
        if !active {
            self.active = false;
            self.sent = None;
            return None;
        }
        if self.active && now_ms < self.next_query {
            return None;
        }
        if !self.active {
            self.source.clone_from(&self.direct);
        }
        self.active = true;
        self.epoch = self.epoch.wrapping_add(1);
        self.sent = None;
        self.responded = false;
        self.next_query = now_ms.saturating_add(1000);
        Some(self.epoch)
    }
    /// Mark a still-active query sent by its transport owner.
    pub fn query(&mut self, epoch: u64, requester: &str) -> Option<String> {
        if !self.active || epoch != self.epoch || !identity(requester) {
            return None;
        }
        self.sent = Some(epoch);
        self.requester = requester.into();
        Some(format!("K? * {requester} 0 0"))
    }
    /// Accept the first valid downstream response for the current sent epoch.
    pub fn accept_key(&mut self, epoch: u64, destination: &str, source: &str, keyed: bool) -> bool {
        // Query records only the current epoch; every epoch change clears `sent`.
        if !self.active
            || self.sent != Some(epoch)
            || self.responded
            || !keyed
            || destination != self.requester
            || source == self.direct
            || !identity(source)
        {
            return false;
        }
        self.responded = true;
        self.source = source.into();
        true
    }
    /// Advisory source retained across the completed receive edge.
    pub fn selected_source(&self) -> &str {
        &self.source
    }
    /// Record a conventional completed digit; hash cancels automatic termination.
    pub fn digit(&mut self, digit: char, now_ms: u64) -> bool {
        if !valid_digit(digit) {
            return false;
        }
        self.digit_deadline = (digit != '#').then(|| now_ms.saturating_add(3000));
        true
    }
    /// Retire the advisory legacy delimiter timer after its source finishes.
    pub fn finish_digits(&mut self) -> bool {
        self.digit_deadline.take().is_some()
    }
    /// Consume one due legacy inactivity deadline in the non-audio owner.
    pub fn expire_digit(&mut self, now_ms: u64) -> bool {
        if self
            .digit_deadline
            .is_some_and(|deadline| now_ms >= deadline)
        {
            self.digit_deadline = None;
            true
        } else {
            false
        }
    }
    /// Earliest control timer; an idle peer without a digit has no timer.
    pub fn deadline_ms(&self) -> Option<u64> {
        self.active
            .then_some(self.next_query)
            .into_iter()
            .chain(self.digit_deadline)
            .min()
    }
}

/// Immutable priming profile retained with an inbound media generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceivePolicy {
    /// Ordinary peer startup target, independently of codec source rate.
    Peer,
    /// Phone pre-roll within its existing inbound ring.
    Phone,
}

/// Consumer-owned receive qualification; the shared ring alone supplies concealment.
pub struct ReceiveState {
    rate: u64,
    target_ms: u64,
    epoch: u64,
    age_native_samples: u64,
    primed: bool,
    draining: bool,
}
impl ReceiveState {
    const CONCEALMENT_SAMPLES: u64 = 48_000 * 60 / 1000;

    /// Establish source units; activity timing always advances at native 48 kHz.
    pub fn new(source_rate: u32) -> Result<Self, AdmissionError> {
        Self::with_policy(source_rate, ReceivePolicy::Peer)
    }

    /// Retain the prepared input's latency policy without another delay owner.
    pub fn with_policy(source_rate: u32, policy: ReceivePolicy) -> Result<Self, AdmissionError> {
        if source_rate == 0 || source_rate > 48000 {
            return Err(AdmissionError::Invalid);
        }
        Ok(Self {
            rate: u64::from(source_rate),
            target_ms: match policy {
                ReceivePolicy::Peer => 260,
                ReceivePolicy::Phone => 160,
            },
            epoch: 0,
            age_native_samples: 0,
            primed: false,
            draining: false,
        })
    }
    /// Decide whether to consume this native block; an ended transport wins immediately.
    /// `epoch` is published only after PCM, and `available` counts input-rate samples.
    pub fn should_render(
        &mut self,
        epoch: u64,
        available: u64,
        ended: bool,
        native_frames: usize,
    ) -> bool {
        let new_pcm = epoch != self.epoch;
        self.epoch = epoch;
        if new_pcm {
            self.age_native_samples = 0;
        }
        let capacity = (self.rate * 300 / 1000).max(512);
        let source_frames = (native_frames as u64).saturating_mul(self.rate) / 48000;
        let remaining = capacity.saturating_sub(source_frames);
        let target = (self.rate * self.target_ms / 1000).min(remaining);
        self.primed |= epoch != 0 && available >= target;
        self.draining |= self.primed && (new_pcm || available > 0);
        !ended && self.draining
    }

    /// Keep already rendered concealment through the grace boundary, including a
    /// partial final block. The next callback still observes the drained state.
    pub(super) fn finish_block(
        &mut self,
        real_samples: Option<usize>,
        audio: &mut [f32],
        concealment: usize,
    ) -> bool {
        let remaining = Self::CONCEALMENT_SAMPLES.saturating_sub(self.age_native_samples);
        if self.rendered(real_samples, audio.len()) {
            return true;
        }
        if real_samples != Some(0) {
            return false;
        }
        let allowed = audio.len().min(remaining as usize).min(concealment);
        let (tail, expired) = audio.split_at_mut(allowed);
        expired.fill(0.0);
        tail.iter().any(|&sample| sample != 0.0)
    }

    /// Keep receive active until real converter output drains, then allow 60 ms of PLC.
    /// Raw input occupancy can reach zero with hundreds of milliseconds still converted.
    pub fn rendered(&mut self, real_samples: Option<usize>, native_frames: usize) -> bool {
        self.age_native_samples = if real_samples.is_some_and(|count| count > 0) {
            0
        } else {
            self.age_native_samples.saturating_add(native_frames as u64)
        };
        self.draining =
            real_samples.is_some() && self.age_native_samples < Self::CONCEALMENT_SAMPLES;
        self.draining
    }
}

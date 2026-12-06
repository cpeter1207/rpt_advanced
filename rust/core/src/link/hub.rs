//! Serial control-plane ownership of peers, admission and reconnect intent.
use super::{
    GroupMemberSelection, PeerIdentity, Protocol, ProtocolId, Route, decimal_identity, identity,
    valid_digit,
};
use crate::access::AccessPolicy;

/// Link setup or publication rejection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmissionError {
    /// Invalid direct ASL identity.
    Identity,
    /// Self, duplicate, retained intent, or transitive route.
    Loop,
    /// Incoming identity is unverified or current access policy denies it.
    Denied,
    /// The peer or text message does not exist or is invalid.
    Invalid,
    /// An asynchronous dial was cancelled, paused, or belongs to an old generation.
    Stale,
    /// The destination protocol cannot represent the requested operation.
    UnsupportedRoute,
}

/// Independent destination-transmit and source-forwarding behavior.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Mode {
    transmit: bool,
    forward: bool,
}
impl Mode {
    /// Receive and transmit.
    pub const TRANSCEIVE: Self = Self {
        transmit: true,
        forward: true,
    };
    /// Receive and forward, without transmitting back to this peer.
    pub const MONITOR: Self = Self {
        transmit: false,
        forward: true,
    };
    /// Deliver station programme to a listener that contributes no source audio.
    pub const LISTEN: Self = Self {
        transmit: true,
        forward: false,
    };
    /// Receive locally only.
    pub const LOCAL_MONITOR: Self = Self {
        transmit: false,
        forward: false,
    };
    /// Receive the attached station's per-call mix-minus.
    /// Forwarding permits the caller's contribution on eligible ordinary network links.
    pub fn phone(forward: bool) -> Self {
        Self {
            transmit: true,
            forward,
        }
    }
    /// Whether this destination receives program audio.
    pub fn transmits(self) -> bool {
        self.transmit
    }
    /// Whether this source contributes to ordinary linked-peer programme.
    pub fn forwards(self) -> bool {
        self.forward
    }
}

pub(super) struct Attached {
    pub name: String,
    pub mode: Mode,
    pub permanent: bool,
    recover_after_loss: bool,
    remote_hung_up: bool,
    pub ended: bool,
    pub routes: Vec<Route>,
    pub group: Option<String>,
    pub group_member: Option<GroupMemberSelection>,
}
impl Attached {
    fn bound_to_group(&self, label: &str) -> bool {
        self.group_member
            .as_ref()
            .is_some_and(|member| member.label() == label)
    }
    pub(super) fn reporting_state(&self) -> (Mode, bool) {
        if self
            .group_member
            .as_ref()
            .is_some_and(|member| member.selection().active() != Some(member.slot()))
        {
            (Mode::MONITOR, true)
        } else {
            (self.mode, false)
        }
    }
}
struct Retry {
    name: String,
    mode: Mode,
    automatic: bool,
    /// Repeat failed attempts until this outage has cleared.
    repeat_after_failure: bool,
    paused: bool,
    /// The last dial failed or the transport was lost since the last operator pause.
    outage_observed: bool,
    due: u64,
    delay: u64,
    attempt: Option<u64>,
    blocked_topology: Option<TopologyEvidence>,
    group: Option<String>,
    group_member: Option<GroupMemberSelection>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TopologyEvidence(Vec<(String, char)>);

/// Owned token permits a dial outside the serialized control owner.
#[derive(Debug)]
pub struct RetryAttempt {
    name: String,
    mode: Mode,
    serial: u64,
    generation: u64,
}

/// One control-owned direct or retained link status record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkStatus {
    /// Exact direct remote identity.
    pub name: String,
    /// Preserved send and source-forwarding behavior.
    pub mode: Mode,
    /// Report this connected standby group member as AllStarLink local-only.
    pub local_only: bool,
    /// Automatic permanent-link intent.
    pub permanent: bool,
    /// Transport has ended but readers have not been reclaimed.
    pub ended: bool,
    /// No published transport; retained connection intent exists.
    pub retrying: bool,
    /// Automatic retry is on hold until the next requested activation.
    pub paused: bool,
    /// Monotonic retry deadline, absent for published peers.
    pub due_ms: Option<u64>,
    /// Automatic recovery is waiting for relevant peer-advertised topology to change.
    pub topology_blocked: bool,
}
impl RetryAttempt {
    /// Destination identity for external directory and dial operations.
    pub fn name(&self) -> &str {
        &self.name
    }
    /// Original routing behavior retained over retries.
    pub fn mode(&self) -> Mode {
        self.mode
    }
}

/// Link control aggregate. Its mutating methods run only in the control owner.
pub struct LinkManager {
    pub(super) local: String,
    pub(super) peers: Vec<Attached>,
    retries: Vec<Retry>,
    pub(super) revision: u64,
    generation: u64,
    serial: u64,
}
impl LinkManager {
    /// Create an empty station link manager.
    pub fn new(local: &str) -> Result<Self, AdmissionError> {
        if crate::config::NodeId::new(local).is_err() || local.contains('\0') {
            return Err(AdmissionError::Identity);
        }
        Ok(Self {
            local: local.into(),
            peers: Vec::new(),
            retries: Vec::new(),
            revision: 1,
            generation: 1,
            serial: 0,
        })
    }
    pub(crate) fn wire_node(&self) -> Option<&str> {
        (!self.local.is_empty()).then_some(self.local.as_str())
    }
    pub(crate) fn configure_wire_node(&mut self, node: Option<&str>) {
        self.local = node.unwrap_or_default().to_owned();
    }
    /// Compare the actual ASL account including leading-zero spellings used on ingress.
    /// This check does not alter the handler's original generic parameter or peer name.
    pub(crate) fn is_wire_self(&self, name: &str) -> bool {
        self.wire_node().is_some_and(|local| {
            local == name
                || (decimal_identity(local)
                    && decimal_identity(name)
                    && local.trim_start_matches('0') == name.trim_start_matches('0'))
        })
    }
    /// Direct ended peers reserve identity; only live topology proves transit reachability.
    pub fn reaches(&self, name: &str, include_paused: bool) -> bool {
        self.peers.iter().any(|peer| {
            peer.name == name || (!peer.ended && peer.routes.iter().any(|route| route.node == name))
        }) || self
            .retries
            .iter()
            .any(|retry| retry.name == name && (include_paused || !retry.paused))
    }
    fn check(&self, name: &str, retries: bool) -> Result<(), AdmissionError> {
        self.check_group(name, retries, None)
    }
    fn check_group(
        &self,
        name: &str,
        retries: bool,
        group: Option<&str>,
    ) -> Result<(), AdmissionError> {
        if !decimal_identity(name) {
            return Err(AdmissionError::Identity);
        }
        if self.is_wire_self(name)
            || self.peers.iter().any(|peer| {
                peer.name == name
                    || (group.is_none()
                        && !peer.ended
                        && peer.routes.iter().any(|route| route.node == name))
            })
            || (retries && self.retries.iter().any(|retry| retry.name == name))
        {
            return Err(AdmissionError::Loop);
        }
        Ok(())
    }
    /// Publish an externally prepared peer only after repeating current admission checks.
    pub fn attach(
        &mut self,
        name: &str,
        mode: Mode,
        permanent: bool,
    ) -> Result<(), AdmissionError> {
        self.attach_group(name, mode, permanent, None)
    }
    /// Attach a group member without advertised-topology loop rejection.
    pub fn attach_group(
        &mut self,
        name: &str,
        mode: Mode,
        permanent: bool,
        group: Option<&str>,
    ) -> Result<(), AdmissionError> {
        self.check_group(name, true, group)?;
        self.publish(
            name,
            mode,
            permanent,
            permanent,
            group.map(str::to_owned),
            None,
        );
        Ok(())
    }
    /// Attach a configured priority member and publish its shared callback selection.
    pub fn attach_member(
        &mut self,
        name: &str,
        mode: Mode,
        permanent: bool,
        member: Option<GroupMemberSelection>,
    ) -> Result<(), AdmissionError> {
        self.attach_bound_member(name, mode, permanent, member, permanent)
    }
    /// Publish an answered outgoing link and retain its intent through transport loss.
    pub(crate) fn attach_outgoing_member(
        &mut self,
        name: &str,
        mode: Mode,
        permanent: bool,
        member: Option<GroupMemberSelection>,
    ) -> Result<(), AdmissionError> {
        self.attach_bound_member(name, mode, permanent, member, true)
    }
    fn attach_bound_member(
        &mut self,
        name: &str,
        mode: Mode,
        permanent: bool,
        member: Option<GroupMemberSelection>,
        recover_after_loss: bool,
    ) -> Result<(), AdmissionError> {
        self.check_group(name, true, member.as_ref().map(GroupMemberSelection::label))?;
        let label = member.as_ref().map(|member| member.label().to_owned());
        self.publish(name, mode, permanent, recover_after_loss, label, member);
        Ok(())
    }
    fn publish(
        &mut self,
        name: &str,
        mode: Mode,
        permanent: bool,
        recover_after_loss: bool,
        group: Option<String>,
        group_member: Option<GroupMemberSelection>,
    ) {
        self.peers.push(Attached {
            name: name.into(),
            mode,
            permanent,
            recover_after_loss,
            remote_hung_up: false,
            ended: false,
            routes: Vec::new(),
            group,
            group_member,
        });
        self.revision = self.revision.wrapping_add(1);
        self.refresh_group_selections();
    }
    fn refresh_group_selections(&self) {
        let mut groups = Vec::<(String, GroupMemberSelection)>::new();
        for member in self
            .peers
            .iter()
            .filter_map(|peer| peer.group_member.as_ref())
            .chain(
                self.retries
                    .iter()
                    .filter_map(|retry| retry.group_member.as_ref()),
            )
        {
            if !groups.iter().any(|(label, _)| label == member.label()) {
                groups.push((member.label().to_owned(), member.clone()));
            }
        }
        for (label, member) in groups {
            let desired = self
                .peers
                .iter()
                .filter(|peer| !peer.ended)
                .filter_map(|peer| peer.group_member.as_ref())
                .filter(|peer| peer.label() == label)
                .map(GroupMemberSelection::slot)
                .min();
            member.selection().publish_desired(desired);
        }
    }
    /// Apply directory verification and deny-first access before accepting incoming IAX.
    pub fn authorize_incoming(
        &self,
        name: &str,
        verified: bool,
        policy: &AccessPolicy,
    ) -> Result<(), AdmissionError> {
        if !policy.allows(name, verified) {
            return Err(AdmissionError::Denied);
        }
        self.check(name, true)
    }
    /// Authorize a configured group member while retaining normal direct-identity checks.
    pub fn authorize_incoming_member(
        &self,
        name: &str,
        verified: bool,
        policy: &AccessPolicy,
        member: Option<&GroupMemberSelection>,
    ) -> Result<(), AdmissionError> {
        if !policy.allows(name, verified) {
            return Err(AdmissionError::Denied);
        }
        self.check_group(name, true, member.map(GroupMemberSelection::label))
    }
    /// Recheck and publish an authorized incoming IAX peer.
    pub fn admit_incoming(
        &mut self,
        name: &str,
        verified: bool,
        policy: &AccessPolicy,
    ) -> Result<(), AdmissionError> {
        self.authorize_incoming(name, verified, policy)?;
        self.attach(name, Mode::TRANSCEIVE, false)
    }
    /// Admit an incoming configured member with the group's topology exception and selection.
    pub fn admit_incoming_member(
        &mut self,
        name: &str,
        verified: bool,
        policy: &AccessPolicy,
        member: Option<GroupMemberSelection>,
    ) -> Result<(), AdmissionError> {
        if !policy.allows(name, verified) {
            return Err(AdmissionError::Denied);
        }
        self.attach_member(name, Mode::TRANSCEIVE, false, member)
    }
    /// Recheck current inbound control permissions, independently of outbound audio intent.
    pub fn remote_digit(&self, name: &str, digit: char, policy: &AccessPolicy) -> bool {
        valid_digit(digit)
            && policy.allows(
                name,
                self.peers
                    .iter()
                    .any(|peer| peer.name == name && !peer.ended),
            )
    }
    /// Replace only a valid complete topology; return whether it proves another direct path.
    pub fn update_topology(&mut self, name: &str, bytes: &[u8]) -> Result<bool, AdmissionError> {
        let Some(Protocol::Topology(routes)) = Protocol::parse(bytes) else {
            return Err(AdmissionError::Invalid);
        };
        let source_group = self
            .peers
            .iter()
            .find(|peer| peer.name == name)
            .ok_or(AdmissionError::Invalid)?
            .group
            .as_deref();
        let looped = source_group.is_none()
            && self.peers.iter().any(|peer| {
                peer.name != name
                    && !peer.ended
                    && routes.iter().any(|route| route.node == peer.name)
            });
        let changed = {
            let peer = self
                .peers
                .iter_mut()
                .find(|peer| peer.name == name)
                .ok_or(AdmissionError::Invalid)?;
            if peer.routes == routes {
                false
            } else {
                peer.routes = routes;
                true
            }
        };
        if changed {
            self.revision = self.revision.wrapping_add(1);
            self.release_changed_topology_blocks();
        }
        Ok(looped)
    }
    /// Suppress an ended peer before external reader reclamation.
    pub fn end(&mut self, name: &str) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.name == name) {
            peer.ended = true;
            self.revision = self.revision.wrapping_add(1);
            self.refresh_group_selections();
        }
    }
    /// Suppress a peer that ended its call and hold any permanent intent.
    pub(crate) fn remote_hangup(&mut self, name: &str) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.name == name) {
            peer.remote_hung_up = true;
        }
        self.end(name);
    }
    /// Reject a proven topology loop without scheduling recovery into it.
    /// The direct identity remains reserved until the adapter reader has been joined.
    pub fn reject_loop(&mut self, name: &str) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.name == name) {
            peer.permanent = false;
            peer.recover_after_loss = false;
        }
        self.end(name);
    }
    /// Remove an ended port after adapter quiescence and retain eligible intent.
    pub fn reclaim(&mut self, name: &str, now_ms: u64) {
        if let Some(index) = self
            .peers
            .iter()
            .position(|peer| peer.name == name && peer.ended)
        {
            let peer = self.peers.remove(index);
            if peer.recover_after_loss && (!peer.remote_hung_up || peer.permanent) {
                self.retries.push(Retry {
                    name: peer.name,
                    mode: peer.mode,
                    automatic: peer.permanent,
                    repeat_after_failure: true,
                    paused: peer.remote_hung_up,
                    outage_observed: !peer.remote_hung_up,
                    due: now_ms,
                    delay: 0,
                    attempt: None,
                    blocked_topology: None,
                    group: peer.group,
                    group_member: peer.group_member,
                });
            }
            self.revision = self.revision.wrapping_add(1);
            self.refresh_group_selections();
        }
    }
    /// Retain the first failed permanent dial even when no channel was published.
    pub fn retain_retry(
        &mut self,
        name: &str,
        mode: Mode,
        now_ms: u64,
    ) -> Result<(), AdmissionError> {
        self.retain_retry_group(name, mode, now_ms, None)
    }
    /// Retain permanent recovery with the group exception preserved across retries.
    pub fn retain_retry_group(
        &mut self,
        name: &str,
        mode: Mode,
        now_ms: u64,
        group: Option<&str>,
    ) -> Result<(), AdmissionError> {
        self.check_group(name, true, group)?;
        self.retries.push(Retry {
            name: name.into(),
            mode,
            automatic: true,
            repeat_after_failure: true,
            paused: false,
            outage_observed: true,
            due: now_ms,
            delay: 0,
            attempt: None,
            blocked_topology: None,
            group: group.map(str::to_owned),
            group_member: None,
        });
        Ok(())
    }
    /// Retain independent retry intent for a configured priority-group member.
    pub fn retain_retry_member(
        &mut self,
        name: &str,
        mode: Mode,
        now_ms: u64,
        member: Option<GroupMemberSelection>,
    ) -> Result<(), AdmissionError> {
        self.check_group(name, true, member.as_ref().map(GroupMemberSelection::label))?;
        self.retries.push(Retry {
            name: name.into(),
            mode,
            automatic: true,
            repeat_after_failure: true,
            paused: false,
            outage_observed: true,
            due: now_ms,
            delay: 0,
            attempt: None,
            blocked_topology: None,
            group: member.as_ref().map(|member| member.label().to_owned()),
            group_member: member,
        });
        self.refresh_group_selections();
        Ok(())
    }
    /// Retain loop-blocked group recovery while tracking direct identity conflicts.
    pub(crate) fn retain_topology_blocked_group(
        &mut self,
        name: &str,
        mode: Mode,
        group: Option<&str>,
        group_member: Option<GroupMemberSelection>,
    ) {
        let evidence = self.topology_evidence(name, group);
        if let Some(retry) = self.retries.iter_mut().find(|retry| retry.name == name) {
            retry.mode = mode;
            retry.automatic = true;
            retry.repeat_after_failure = true;
            retry.paused = false;
            retry.attempt = None;
            retry.outage_observed = true;
            retry.blocked_topology = Some(evidence);
            retry.group = group.map(str::to_owned);
            retry.group_member = group_member;
            return;
        }
        self.retries.push(Retry {
            name: name.into(),
            mode,
            automatic: true,
            repeat_after_failure: true,
            paused: false,
            outage_observed: true,
            due: 0,
            delay: 0,
            attempt: None,
            blocked_topology: Some(evidence),
            group: group.map(str::to_owned),
            group_member,
        });
        self.refresh_group_selections();
    }
    /// Acquire one due dial token, keeping external I/O outside control ownership.
    pub fn take_retry(&mut self, now_ms: u64) -> Option<RetryAttempt> {
        let retry = self.retries.iter_mut().find(|retry| {
            !retry.paused
                && retry.blocked_topology.is_none()
                && retry.attempt.is_none()
                && now_ms >= retry.due
        })?;
        self.serial = self.serial.wrapping_add(1);
        retry.attempt = Some(self.serial);
        Some(RetryAttempt {
            name: retry.name.clone(),
            mode: retry.mode,
            serial: self.serial,
            generation: self.generation,
        })
    }
    /// Whether this exact generation and dial serial still own the retained retry.
    pub(crate) fn owns_retry(&self, attempt: &RetryAttempt) -> bool {
        attempt.generation == self.generation
            && self
                .retries
                .iter()
                .any(|retry| retry.name == attempt.name && retry.attempt == Some(attempt.serial))
    }
    /// Final generation, cancellation, pause, and loop gate before answered-peer publication.
    pub fn publish_retry(&mut self, attempt: &RetryAttempt) -> Result<(), AdmissionError> {
        if attempt.generation != self.generation {
            return Err(AdmissionError::Stale);
        }
        let Some(index) = self.retries.iter().position(|retry| {
            retry.name == attempt.name && retry.attempt == Some(attempt.serial) && !retry.paused
        }) else {
            return Err(AdmissionError::Stale);
        };
        if let Err(error) =
            self.check_group(&attempt.name, false, self.retries[index].group.as_deref())
        {
            // Retained retry identities are already validated; only topology can
            // change admission while this serial control owner holds the token.
            self.retries[index].outage_observed = true;
            self.retries[index].blocked_topology =
                Some(self.topology_evidence(&attempt.name, self.retries[index].group.as_deref()));
            return Err(error);
        }
        let automatic = self.retries[index].automatic;
        let group = self.retries[index].group.clone();
        let member = self.retries[index].group_member.clone();
        self.publish(&attempt.name, attempt.mode, automatic, true, group, member);
        Ok(())
    }
    /// Release a dial token, retrying failures at 1, 2, 4...300 seconds.
    pub fn finish_retry(&mut self, attempt: RetryAttempt, success: bool, now_ms: u64) {
        let Some(index) = self
            .retries
            .iter()
            .position(|retry| retry.name == attempt.name && retry.attempt == Some(attempt.serial))
        else {
            return;
        };
        if self.retries[index].blocked_topology.is_some() {
            self.retries[index].attempt = None;
            return;
        }
        if success
            || attempt.generation != self.generation
            || self.peers.iter().any(|peer| peer.name == attempt.name)
            || !self.retries[index].repeat_after_failure
        {
            self.retries.remove(index);
            return;
        }
        let retry = &mut self.retries[index];
        retry.attempt = None;
        if !retry.paused {
            retry.outage_observed = true;
            retry.delay = retry.delay.saturating_mul(2).clamp(1000, 300000);
            retry.due = now_ms.saturating_add(retry.delay);
        }
    }
    /// Explicit cancellation invalidates an in-flight token immediately.
    pub fn cancel_retry(&mut self, name: &str) {
        self.retries.retain(|retry| retry.name != name);
    }
    /// Group outage telemetry requires an ended transport or an observed failed attempt.
    pub(crate) fn member_unavailable(&self, remote: &str) -> bool {
        if let Some(peer) = self.peers.iter().find(|peer| peer.name == remote) {
            return peer.ended && !peer.remote_hung_up;
        }
        self.retries
            .iter()
            .any(|retry| retry.name == remote && retry.outage_observed)
    }

    /// Pause retained intent without cancelling it.
    pub fn pause_retries(&mut self) {
        for retry in &mut self.retries {
            retry.paused = true;
            retry.outage_observed = false;
        }
    }

    /// Resume retained intent with immediate first attempts.
    pub fn resume_retries(&mut self, now_ms: u64) {
        for retry in &mut self.retries {
            retry.paused = false;
            retry.delay = 0;
            retry.due = now_ms;
            retry.blocked_topology = None;
        }
    }

    /// Resume one paused permanent retry after an explicit per-node reconnect.
    pub fn resume_permanent_retry(&mut self, name: &str, mode: Mode, now_ms: u64) -> bool {
        let Some(retry) = self
            .retries
            .iter_mut()
            .find(|retry| retry.name == name && retry.automatic && retry.paused)
        else {
            return false;
        };
        retry.mode = mode;
        retry.paused = false;
        retry.due = now_ms;
        retry.delay = 0;
        retry.attempt = None;
        retry.blocked_topology = None;
        true
    }

    /// Resume only automatic permanent recovery records.
    pub fn resume_permanent_retries(&mut self, now_ms: u64) {
        self.resume_permanent_filtered(now_ms, None);
    }

    /// Resume automatic permanent recovery for the selected protocol.
    pub(crate) fn resume_permanent_filtered(&mut self, now_ms: u64, protocol: Option<ProtocolId>) {
        for retry in self.retries.iter_mut().filter(|retry| {
            retry.automatic && PeerIdentity::matches_protocol(&retry.name, protocol)
        }) {
            retry.paused = false;
            retry.delay = 0;
            retry.due = now_ms;
            retry.blocked_topology = None;
        }
    }

    /// Invalidate pending asynchronous work when the owning runtime changes.
    pub fn invalidate_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        for retry in &mut self.retries {
            retry.attempt = None;
            retry.due = 0;
            retry.delay = 0;
            retry.blocked_topology = None;
        }
    }

    /// A matching active ungrouped permanent connection or its existing outage recovery.
    /// An indirect advertised route or a pending owner that has been paused is not a match.
    pub(crate) fn active_permanent(&self, name: &str, mode: Mode) -> bool {
        self.peers.iter().any(|p| {
            p.name == name && p.mode == mode && p.permanent && !p.ended && p.group.is_none()
        }) || self.retries.iter().any(|r| {
            r.name == name
                && r.mode == mode
                && r.automatic
                && !r.paused
                && r.group.is_none()
                && r.blocked_topology.is_none()
                && !self.peers.iter().any(|p| {
                    p.name == name || !p.ended && p.routes.iter().any(|route| route.node == name)
                })
        })
    }
    /// Exact permanent route ownership, including paused recovery intent.
    pub fn owns_permanent(&self, name: &str) -> bool {
        self.peers
            .iter()
            .any(|peer| peer.name == name && peer.permanent && !peer.ended)
            || self
                .retries
                .iter()
                .any(|retry| retry.name == name && retry.automatic)
    }

    pub(crate) fn manual_permanent_links(&self) -> impl Iterator<Item = (&str, Mode)> {
        self.peers
            .iter()
            .filter(|peer| peer.permanent && peer.group.is_none() && peer.group_member.is_none())
            .map(|peer| (peer.name.as_str(), peer.mode))
            .chain(
                self.retries
                    .iter()
                    .filter(|retry| {
                        retry.automatic && retry.group.is_none() && retry.group_member.is_none()
                    })
                    .map(|retry| (retry.name.as_str(), retry.mode)),
            )
    }

    pub(crate) fn attached_group_member(&self, name: &str, label: &str) -> bool {
        self.peers
            .iter()
            .any(|peer| peer.name == name && !peer.ended && peer.bound_to_group(label))
    }

    /// Keep the retiring identity reserved until the host acknowledges reader detachment.
    pub(crate) fn withdraw_held_member(&mut self, name: &str, label: &str) -> bool {
        let mut detach = false;
        if let Some(peer) = self
            .peers
            .iter_mut()
            .find(|peer| peer.name == name && (peer.permanent || peer.bound_to_group(label)))
        {
            detach = !peer.ended;
            peer.permanent = false;
            peer.recover_after_loss = false;
            if detach {
                self.end(name);
            }
        }
        self.disconnect_permanent(name);
        detach
    }

    /// Cancel recovery and unpublish one temporary peer before external reader detachment.
    pub fn disconnect(&mut self, name: &str) -> bool {
        self.disconnect_mode(name, false)
    }

    /// Cancel recovery and unpublish one permanent peer, invalidating in-flight results.
    pub fn disconnect_permanent(&mut self, name: &str) -> bool {
        self.disconnect_mode(name, true)
    }

    fn disconnect_mode(&mut self, name: &str, permanent: bool) -> bool {
        let retry_count = self.retries.len();
        self.retries
            .retain(|retry| retry.name != name || retry.automatic != permanent);
        let before = self.peers.len();
        self.peers
            .retain(|peer| peer.name != name || peer.permanent != permanent);
        let changed_peer = before != self.peers.len();
        if changed_peer {
            self.revision = self.revision.wrapping_add(1);
        }
        let changed = changed_peer || retry_count != self.retries.len();
        if changed {
            self.refresh_group_selections();
        }
        changed
    }

    /// Copy status on control; no allocation or formatting occurs in audio workers.
    pub fn snapshot(&self) -> Vec<LinkStatus> {
        self.peers
            .iter()
            .map(|peer| {
                let (mode, local_only) = peer.reporting_state();
                LinkStatus {
                    name: peer.name.clone(),
                    mode,
                    local_only,
                    permanent: peer.permanent,
                    ended: peer.ended,
                    retrying: false,
                    paused: false,
                    due_ms: None,
                    topology_blocked: false,
                }
            })
            .chain(
                self.retries
                    .iter()
                    .filter(|retry| !self.peers.iter().any(|peer| peer.name == retry.name))
                    .map(|retry| LinkStatus {
                        name: retry.name.clone(),
                        mode: if retry.group_member.is_some() {
                            Mode::MONITOR
                        } else {
                            retry.mode
                        },
                        local_only: false,
                        permanent: retry.automatic,
                        ended: false,
                        retrying: true,
                        paused: retry.paused,
                        due_ms: retry.blocked_topology.is_none().then_some(retry.due),
                        topology_blocked: retry.blocked_topology.is_some(),
                    }),
            )
            .collect()
    }

    /// Cancel temporary recovery and unpublish links requiring external stop/drain.
    pub fn disconnect_temporary(&mut self) -> Vec<String> {
        self.retries.retain(|retry| retry.automatic);
        let removed = self
            .peers
            .iter()
            .filter(|peer| !peer.permanent)
            .map(|peer| peer.name.clone())
            .collect();
        self.peers.retain(|peer| peer.permanent);
        self.revision = self.revision.wrapping_add(1);
        self.refresh_group_selections();
        removed
    }

    /// Unpublish permanent links and pause their retry intent, preserving temporary links.
    pub fn disconnect_permanent_all(&mut self) -> Vec<String> {
        self.disconnect_filtered(true, None)
    }

    /// Unpublish every link and pause original intent for explicit reconnect-all.
    pub fn disconnect_all(&mut self) -> Vec<String> {
        self.disconnect_filtered(false, None)
    }

    pub(crate) fn disconnect_filtered(
        &mut self,
        permanent_only: bool,
        protocol: Option<ProtocolId>,
    ) -> Vec<String> {
        if protocol.is_some() && !permanent_only {
            // A temporary account link can be dialed again explicitly after Disconnect All.
            self.retries.retain(|retry| {
                retry.automatic || !PeerIdentity::matches_protocol(&retry.name, protocol)
            });
        }
        for retry in self.retries.iter_mut().filter(|retry| {
            (!permanent_only || retry.automatic)
                && PeerIdentity::matches_protocol(&retry.name, protocol)
        }) {
            retry.paused = true;
            retry.outage_observed = false;
            // An explicit reconnect-all keeps the original one-shot temporary dial.
            retry.repeat_after_failure = retry.automatic;
            if permanent_only || protocol.is_some() {
                retry.attempt = None;
            }
        }
        let mut removed = Vec::new();
        let mut retained = Vec::with_capacity(self.peers.len());
        for peer in self.peers.drain(..) {
            if (permanent_only && !peer.permanent)
                || !PeerIdentity::matches_protocol(&peer.name, protocol)
            {
                retained.push(peer);
                continue;
            }
            removed.push(peer.name.clone());
            if peer.permanent || protocol.is_none() {
                self.retries.push(Retry {
                    name: peer.name,
                    mode: peer.mode,
                    automatic: peer.permanent,
                    repeat_after_failure: peer.permanent,
                    paused: true,
                    outage_observed: false,
                    due: 0,
                    delay: 0,
                    attempt: None,
                    blocked_topology: None,
                    group: peer.group,
                    group_member: peer.group_member,
                });
            }
        }
        self.peers = retained;
        self.revision = self.revision.wrapping_add(1);
        self.refresh_group_selections();
        removed
    }

    /// Stop admissions from old dial tokens and unpublish all owned intent.
    /// The adapter drains readers before releasing returned channel identities.
    pub fn close(&mut self) -> Vec<String> {
        self.invalidate_generation();
        self.retries.clear();
        self.revision = self.revision.wrapping_add(1);
        let removed = self.peers.drain(..).map(|peer| peer.name).collect();
        self.refresh_group_selections();
        removed
    }

    /// Route advisory key messages, reporting only local receiver carrier state.
    pub fn relay_key(
        &self,
        ingress: &str,
        message: &Protocol,
        local_receiving: bool,
        transitioned_ms: u64,
        now_ms: u64,
    ) -> Vec<(String, String)> {
        if !self
            .peers
            .iter()
            .any(|peer| peer.name == ingress && !peer.ended)
        {
            return Vec::new();
        }
        match message {
            Protocol::Query { requester } if !self.is_wire_self(requester) => {
                let age = if transitioned_ms == 0 {
                    0
                } else {
                    now_ms.saturating_sub(transitioned_ms) / 1000
                };
                let mut output = Vec::new();
                if identity(&self.local) {
                    output.push((
                        ingress.to_owned(),
                        format!(
                            "K {requester} {} {} {age}",
                            self.local,
                            u8::from(local_receiving)
                        ),
                    ));
                }
                output.extend(
                    self.eligible(ingress, requester)
                        .map(|peer| (peer.name.clone(), format!("K? * {requester} 0 0"))),
                );
                output
            }
            Protocol::Key {
                destination,
                source,
                keyed,
                age_seconds,
            } if !self.is_wire_self(destination) => {
                let text = format!(
                    "K {destination} {source} {} {age_seconds}",
                    u8::from(*keyed)
                );
                if let Some(peer) = self
                    .eligible(ingress, source)
                    .find(|peer| peer.name == *destination)
                {
                    return vec![(peer.name.clone(), text)];
                }
                self.eligible(ingress, source)
                    .map(|peer| (peer.name.clone(), text.clone()))
                    .collect()
            }
            _ => Vec::new(),
        }
    }
    /// Route an addressed command intact, preferring its direct destination over a relay flood.
    /// Empty ingress denotes local origination; a relay never echoes ingress or claimed source.
    pub fn relay_digit(&self, ingress: &str, message: &Protocol) -> Vec<(String, String)> {
        if !ingress.is_empty()
            && !self
                .peers
                .iter()
                .any(|peer| peer.name == ingress && !peer.ended)
        {
            return Vec::new();
        }
        let Protocol::RemoteDigit {
            destination,
            source,
            sequence,
            digit,
        } = message
        else {
            return Vec::new();
        };
        if self.is_wire_self(destination) {
            return Vec::new();
        }
        let text = format!("D {destination} {source} {sequence} {digit}");
        if let Some(peer) = self
            .eligible(ingress, source)
            .find(|peer| &peer.name == destination)
        {
            return vec![(peer.name.clone(), text)];
        }
        self.eligible(ingress, source)
            .map(|peer| (peer.name.clone(), text.clone()))
            .collect()
    }
    fn eligible<'a>(
        &'a self,
        ingress: &'a str,
        source: &'a str,
    ) -> impl Iterator<Item = &'a Attached> {
        self.peers
            .iter()
            .filter(move |peer| !peer.ended && peer.name != ingress && peer.name != source)
    }

    fn topology_evidence(&self, name: &str, group: Option<&str>) -> TopologyEvidence {
        if group.is_some() {
            return TopologyEvidence(
                self.peers
                    .iter()
                    .filter(|peer| peer.name == name)
                    .map(|peer| (peer.name.clone(), 'D'))
                    .collect(),
            );
        }
        let mut evidence = self
            .peers
            .iter()
            .filter(|peer| !peer.ended)
            .flat_map(|peer| {
                peer.routes
                    .iter()
                    .filter(move |route| route.node == name)
                    .map(|route| (peer.name.clone(), route.mode))
            })
            .collect::<Vec<_>>();
        evidence.sort_unstable();
        evidence.dedup();
        TopologyEvidence(evidence)
    }

    fn release_changed_topology_blocks(&mut self) {
        let released = self
            .retries
            .iter()
            .enumerate()
            .filter_map(|(index, retry)| {
                retry
                    .blocked_topology
                    .as_ref()
                    .filter(|evidence| {
                        **evidence != self.topology_evidence(&retry.name, retry.group.as_deref())
                    })
                    .map(|_| index)
            })
            .collect::<Vec<_>>();
        for index in released {
            let retry = &mut self.retries[index];
            retry.blocked_topology = None;
            retry.attempt = None;
            retry.delay = 0;
            retry.due = 0;
        }
    }
}

#[cfg(test)]
#[path = "hub_tests.rs"]
mod tests;

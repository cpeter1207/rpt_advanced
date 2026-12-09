//! Capture public status from the confirmed Host. Native registration queries run off its executor.
use super::*;
use crate::{
    abi,
    management::{
        live::{
            Call, Dial, Disconnect, Domain, Peer, Port, Receive, Registration, WebRtcObservation,
        },
        status::edges::{Edge, Payload},
    },
};
use rpt_advanced_core::config::resources::candidate::ResourceId as Id;
use rpt_advanced_core::link::LinkStatus;
use serde_json::json;
use std::{collections::BTreeMap, mem::size_of};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Account {
    Asl {
        generation: u64,
        wire: u64,
        udp_port: u32,
    },
    Echo {
        label: u64,
    },
    Phone {
        generation: u64,
    },
}

pub(crate) type Selection = BTreeMap<(Id, Id), Account>;

/// Identity-only receipt while one connection awaits its core ingress acknowledgement.
#[derive(Clone)]
pub(crate) struct PendingAslDial {
    pub(crate) station: Id,
    pub(crate) account: abi::rptadv_asl_identity_v1,
    pub(crate) generation: u64,
    pub(crate) admission: crate::lifecycle::MediaAdmission,
}

/// Small receipts for one current station owner, independent of transport-owned status.
#[derive(Default)]
pub(super) struct Handoff {
    pub(super) generation: u64,
    disconnect: Option<Disconnect>,
    dial: Option<Dial>,
}

impl Account {
    pub(crate) fn observe(self, host: HostServices, port: Id, account: Id) -> Option<Registration> {
        let mut fresh = None;
        let mut available = None;
        let (state, registered, generation) = match self {
            Self::Asl {
                generation,
                wire,
                udp_port,
            } => {
                let id = abi::rptadv_asl_identity_v1 {
                    station_uuid: *port.uuid().as_bytes(),
                    account_uuid: *account.uuid().as_bytes(),
                    wire,
                    generation,
                    udp_port,
                    reserved: 0,
                };
                let mut code = 0;
                let observe = host.asl_provider().ok()?.observe?;
                if unsafe { observe(host.context(), &id, &mut code) } != 0 {
                    return None;
                }
                let name = *[
                    "disabled",
                    "dormant",
                    "pending",
                    "registered",
                    "retry",
                    "withdrawn",
                ]
                .get(code as usize)?;
                (name, code == 3, generation)
            }
            Self::Phone { generation } => {
                let result = host.phone_account_status(port, account, generation)?;
                let name = *["inactive", "starting", "registered", "retiring", "failed"]
                    .get(result.state as usize)?;
                (name, result.state == 2, result.generation)
            }
            Self::Echo { label } => {
                let mut result = abi::rptadv_managed_echo_status_v1 {
                    struct_size: size_of::<abi::rptadv_managed_echo_status_v1>() as u32,
                    abi_version: 1,
                    generation: 0,
                    state: 0,
                    registered: 0,
                    fresh: 0,
                    available: 0,
                };
                let observe = host.echo_provider().ok()?.observe?;
                if unsafe {
                    observe(
                        host.context(),
                        port.uuid().as_bytes().as_ptr(),
                        account.uuid().as_bytes().as_ptr(),
                        label,
                        &mut result,
                    )
                } != 0
                    || result.abi_version != 1
                    || result.struct_size < size_of::<abi::rptadv_managed_echo_status_v1>() as u32
                    || result.generation == 0
                    || result.registered > 1
                    || result.available > 1
                    || result.fresh > 1
                {
                    return None;
                }
                let name = match result.state {
                    1 => "registering",
                    2 => "online",
                    3 => "retrying",
                    _ => return None,
                };
                fresh = Some(result.fresh == 1);
                available = Some(result.available == 1);
                (name, result.registered == 1, result.generation)
            }
        };
        Some(Registration {
            state,
            registered,
            generation,
            fresh,
            available,
        })
    }
}

impl Host {
    /// Publish callback-origin edges with the current station's command authority.
    pub(super) fn collect_radio_status(
        &self,
        local: &str,
        generation: Option<u64>,
        status: &crate::worker::RadioStatus,
    ) {
        use crate::management::status::edges::{Edge, Payload};
        if status.edges.lost() {
            self.status_edges.mark_lost();
        }
        let owner = local.parse::<Id>().ok().zip(generation);
        while let Some(edge) = status.edges.pop() {
            if let Some((port, generation)) = owner {
                self.status_edges.push(Edge {
                    port,
                    generation,
                    at_ms: edge.at_ms,
                    payload: Payload::Radio(edge.signal),
                });
            }
        }
    }
    pub(crate) fn status_selection(&self) -> Selection {
        let mut selected = Selection::new();
        for a in self.asl.observations() {
            let id = a.identity();
            selected.insert(
                (a.station, a.account),
                Account::Asl {
                    generation: id.generation,
                    wire: id.wire,
                    udp_port: id.udp_port,
                },
            );
        }
        for (port, account, label) in self.echo.observations() {
            selected.insert((port, account), Account::Echo { label });
        }
        for (port, account, generation) in self.phone_accounts.observations() {
            selected.insert((port, account), Account::Phone { generation });
        }
        selected
    }

    pub(super) fn record_disconnect(&mut self, local: &str, receipt: Disconnect) {
        if let Ok(port) = local.parse()
            && let Some(generation) = self.handoff_owner(local)
        {
            self.handoff_receipt(port, generation).disconnect = Some(receipt);
        }
    }

    pub(crate) fn handoff_owner(&mut self, local: &str) -> Option<u64> {
        self.runtime
            .node(local)?
            .command_work()
            .map(|work| work.id())
    }

    pub(crate) fn record_asl_dial(
        &mut self,
        dial: PendingAslDial,
        local: &str,
        remote: &str,
        attached: bool,
    ) {
        if dial.admission.current()
            && self.handoff_owner(local) == Some(dial.generation)
            && self
                .asl_account(dial.station)
                .is_ok_and(|current| current.matches(&dial.account))
        {
            self.handoff_receipt(dial.station, dial.generation).dial = Some(Dial {
                node: remote.to_owned(),
                attached,
            });
        }
    }

    fn handoff_receipt(&mut self, id: Id, generation: u64) -> &mut Handoff {
        let receipt = self.handoff_status.entry(id).or_default();
        if receipt.generation != generation {
            *receipt = Handoff {
                generation,
                ..Handoff::default()
            };
        }
        receipt
    }

    pub(crate) fn live_domain(
        &mut self,
        owners: &BTreeMap<Id, u64>,
        clock: RuntimeClock,
    ) -> Result<Domain, RuntimeError> {
        let now_ms = clock.now_ms;
        let mut domain = Domain::default();
        for (id, generation) in owners {
            let local = id.to_string();
            let node = self.runtime.node(&local).ok_or(RuntimeError::MissingNode)?;
            if node
                .command_work()
                .is_none_or(|work| work.id() != *generation)
            {
                return Err(RuntimeError::Rejected);
            }
            let mut port = Port {
                receiver: Some(node.radio_receive_status().into()),
                calendar: node.calendar_observation(),
                audio_generation: node.status(now_ms).active,
                ..Port::default()
            };
            if let Some(receipt) = self
                .handoff_status
                .get(id)
                .filter(|r| r.generation == *generation)
            {
                port.last_disconnect = receipt.disconnect.clone();
                port.last_dial = receipt.dial.clone();
            }
            for (event, issue, terminal) in node.observed_events() {
                let mut fields = serde_json::json!(terminal);
                fields["issue"] = serde_json::json!(issue);
                domain.resources.insert(
                    (
                        rpt_advanced_core::config::resources::candidate::ResourceScope::Port(*id),
                        event,
                    ),
                    fields,
                );
            }
            let links = node.links();
            port.allstarlink_permanent_paused =
                links.permanent_links_paused(ProtocolId::AllStarLink);
            port.echolink_permanent_paused = links.permanent_links_paused(ProtocolId::EchoLink);
            let logical = links.manager().snapshot();
            port.peers = links
                .ingress_receive_status()
                .filter_map(|(identity, rx)| {
                    if let Some(binding) = identity.webrtc_binding() {
                        let application = self.applications.iter().find(|app| {
                            app.port == *id && app.binding.uuid() == binding && app.live()
                        })?;
                        let status = application.status_observation()?;
                        let keyed = application
                            .receive_status()
                            .and_then(|(keys, _)| keys.key());
                        let peer = webrtc_peer(&status, rx.into(), keyed);
                        port.webrtc.insert(status.binding, status);
                        return Some(peer);
                    }
                    let alias = identity.operator_alias();
                    let owner = self.peers.iter().find(|peer| {
                        peer.local == local
                            && !peer.superseded
                            && alias.as_ref().is_some_and(|alias| alias == &peer.remote)
                    });
                    let status = logical
                        .iter()
                        .find(|status| alias.as_ref().is_some_and(|alias| alias == &status.name));
                    let row = peer_value(identity, rx.into(), status, owner);
                    if let Some(owner) = owner {
                        port.link_meters.insert(
                            (
                                numeric_peer_id(identity),
                                owner.control.connection_generation(),
                            ),
                            owner.control.status_meters(),
                        );
                    }
                    Some(row)
                })
                .collect();
            // Retry intent has no active ingress transport and does not masquerade as one.
            port.link_retries = logical
                .iter()
                .filter(|status| status.retrying)
                .filter_map(|status| {
                    let identity = PeerIdentity::from_operator(&status.name).ok()?;
                    Some(peer_value(
                        &identity,
                        Receive {
                            muted: false,
                            active: false,
                        },
                        Some(status),
                        None,
                    ))
                })
                .collect();
            port.peers.sort_unstable_by(|a, b| {
                (a.kind, &a.node, &a.call_id, &a.media_binding).cmp(&(
                    b.kind,
                    &b.node,
                    &b.call_id,
                    &b.media_binding,
                ))
            });
            let _ = site::with_live_station(&self.leases, &local, |worker, status| {
                port.meters = worker.meters();
                port.status_meters = worker.status_meters();
                port.physical_status = worker.physical_status(now_ms);
                port.receive_sample_ms = status.receive_sample_time();
                port.physical_transmit = status.physical_transmit(now_ms);
                port.transmit_key_requested = status.recent_transmit_request(now_ms);
                port.transmit_policy = status.recent_transmit_policy(now_ms);
            });
            domain.ports.insert(*id, port);
        }
        for (local, call, meters) in self.phone_calls.observations() {
            if let Ok(id) = local.parse::<Id>()
                && let Some(port) = domain.ports.get_mut(&id)
            {
                if let Some(meters) = meters {
                    port.call_meters
                        .insert((call.call_id.clone(), call.generation), meters);
                }
                port.calls.push(call);
            }
        }
        for attempt in &self.phone_dials {
            let (port, station, id, value) = attempt.status_observation();
            if let Some(projected) = domain
                .ports
                .get_mut(&port)
                .filter(|_| owners.get(&port).copied() == station)
            {
                projected.phone_progress.insert(id.to_string(), (id, value));
            }
        }
        for port in domain.ports.values_mut() {
            port.calls
                .sort_unstable_by(|a, b| a.call_id.cmp(&b.call_id));
        }
        self.live_site_status(&mut domain, clock);
        Ok(domain)
    }
}

/// Latest public call state on the exact station generation, used to publish real transitions.
pub(super) type PhoneObservations = BTreeMap<(Id, String), (u64, Call)>;

fn mode_label(mode: Mode) -> &'static str {
    if mode.transmits() {
        "transceive"
    } else if mode.forwards() {
        "monitor"
    } else {
        "local-monitor"
    }
}

fn peer_value(
    identity: &PeerIdentity,
    receive: Receive,
    logical: Option<&LinkStatus>,
    owner: Option<&PeerOwner>,
) -> Peer {
    let connection = owner.map(|peer| peer.control.connection_generation());
    let media = owner.and_then(|peer| {
        let snapshot = peer.control.snapshot().ok()?;
        let jitter = snapshot.peer.map(|provider| {
            json!({
                "queued_packets": provider.jitter_queued_packets,
                "delay_samples": provider.jitter_delay_samples,
                "buffered_samples": provider.jitter_buffered_span_samples.to_string(),
                "late_drops": provider.jitter_late_drops.to_string(),
                "duplicate_drops": provider.jitter_duplicate_drops.to_string(),
                "full_drops": provider.jitter_full_drops.to_string(),
                "missing_samples": provider.jitter_missing_samples.to_string(),
                "codec_plc_samples": (provider.echo_valid != 0)
                    .then(|| provider.echo_codec_plc_samples.to_string())
            })
        });
        Some(json!({
            "codec": peer.control.codec,
            "input_rate_hz": snapshot.input_rate,
            "ring": {
                "available_samples": snapshot.ring.available_samples.to_string(),
                "target_samples": snapshot.ring.target_samples.to_string(),
                "missing_samples": snapshot.ring.missing_samples.to_string(),
                "discarded_samples": snapshot.ring.discarded_samples.to_string(),
                "ratio_correction_ppm": snapshot.ring.ratio_correction_ppm,
            },
            "egress": {
                "accepted_packets": snapshot.egress.accepted.to_string(),
                "blocked_attempts": snapshot.egress.blocked.to_string(),
                "expired_native_samples": snapshot.egress.expired_native_samples.to_string(),
                "rejected_native_samples": snapshot.egress.rejected_native_samples.to_string()
            },
            "jitter": jitter
        }))
    });
    Peer {
        kind: protocol_label(identity.protocol()),
        node: identity.node().map(str::to_owned),
        call_id: identity.call_id().map(|id| id.to_string()),
        media_binding: None,
        connection,
        connection_generation: connection.map(|id| id.to_string()),
        direction: owner
            .map(|peer| {
                if peer.control.status_outgoing {
                    "outgoing"
                } else {
                    "incoming"
                }
            })
            .or_else(|| {
                logical
                    .is_some_and(|status| status.retrying)
                    .then_some("outgoing")
            }),
        mode: logical
            .map(|status| mode_label(status.mode))
            .or_else(|| owner.map(|peer| mode_label(peer.mode))),
        permanent: logical.map(|status| status.permanent),
        group_selected: owner.and_then(|peer| {
            peer.group
                .as_ref()
                .map(|group| group.selection().active() == Some(group.slot()))
        }),
        state: match logical {
            Some(status) if status.paused => "paused",
            Some(status) if status.retrying => "retrying",
            Some(status) if status.ended => "disconnected",
            _ => "connected",
        },
        quality: "valid",
        transmit_keyed: owner.and_then(|peer| peer.control.receive_status_key()),
        media,
        receive,
    }
}

fn webrtc_peer(status: &WebRtcObservation, receive: Receive, keyed: Option<bool>) -> Peer {
    Peer {
        kind: protocol_label(ProtocolId::WebRtc),
        node: None,
        call_id: None,
        media_binding: Some(status.binding.to_string()),
        connection: Some(status.connection_generation),
        connection_generation: Some(status.connection_generation.to_string()),
        direction: Some("incoming"),
        mode: Some(if status.transceive {
            "transceive"
        } else {
            "listen"
        }),
        permanent: None,
        group_selected: None,
        state: "connected",
        quality: "valid",
        transmit_keyed: keyed,
        media: (status.sender_rate.is_some() || !status.receiver_quality.is_empty()).then(|| {
            json!({
                "sender_relative_clock": status.sender_rate,
                "receiver_quality": status.receiver_quality,
                "receiver_quality_origin": "authenticated_peer_report",
            })
        }),
        receive,
    }
}

/// Format the numeric identity returned by the network operator-alias parser.
fn numeric_peer_id(identity: &PeerIdentity) -> String {
    format!(
        "{}:{}",
        protocol_label(identity.protocol()),
        identity
            .node()
            .expect("operator alias identifies a numeric peer")
    )
}

impl Host {
    /// Record network publication only when the peer's actual ingress is acknowledged.
    pub(super) fn peer_status_connected(&mut self, local: &str, connection: u64, at_ms: u64) {
        let Some(peer) = self
            .peers
            .iter_mut()
            .find(|peer| peer.control.connection_generation() == connection)
        else {
            return;
        };
        if std::mem::replace(&mut peer.control.status_connected, true) {
            return;
        }
        // Earlier transport observations have no published ingress yet.
        peer.control.discard_receive_status_edges();
        let (Some(identity), Some(port), Some(node)) = (
            PeerIdentity::from_operator(&peer.remote).ok(),
            local.parse().ok(),
            self.runtime.node(local),
        ) else {
            return;
        };
        let Some(work) = node.command_work() else {
            return;
        };
        let id = numeric_peer_id(&identity);
        let logical = node
            .links()
            .manager()
            .snapshot()
            .into_iter()
            .find(|s| s.name == peer.remote);
        let reply = peer.control.reply_target();
        // The serialized owner publishes the new ingress before any mute command can select it.
        let status = peer_value(
            &identity,
            Receive {
                muted: false,
                active: reply.active(),
            },
            logical.as_ref(),
            Some(peer),
        );
        self.status_edges.push(Edge {
            port,
            generation: work.id(),
            at_ms,
            payload: Payload::Peer {
                id,
                connection,
                kind: "link.connected",
                value: Some(json!(status)),
            },
        });
    }

    /// Preserve every accepted provider key transition before processing a disconnect.
    pub(super) fn collect_peer_status_edges(&mut self) {
        self.collect_webrtc_status_edges();
        for peer in self
            .peers
            .iter()
            .filter(|peer| peer.control.status_connected && !peer.superseded)
        {
            if peer.control.receive_status_lost() {
                self.status_edges.mark_lost();
            }
            let Some(first) = peer.control.take_receive_status_edge() else {
                continue;
            };
            let (Some(identity), Some(port), Some(node)) = (
                PeerIdentity::from_operator(&peer.remote).ok(),
                peer.local.parse().ok(),
                self.runtime.node(&peer.local),
            ) else {
                continue;
            };
            let Some(work) = node.command_work() else {
                continue;
            };
            let id = numeric_peer_id(&identity);
            let logical = node
                .links()
                .manager()
                .snapshot()
                .into_iter()
                .find(|s| s.name == peer.remote);
            let connection = peer.control.connection_generation();
            let muted = peer.control.reply_target().rx_muted();
            let mut status = peer_value(
                &identity,
                Receive {
                    muted,
                    active: false,
                },
                logical.as_ref(),
                Some(peer),
            );
            for (at_ms, keyed) in std::iter::once(first)
                .chain(std::iter::from_fn(|| peer.control.take_receive_status_edge()).take(63))
            {
                status.transmit_keyed = Some(keyed);
                status.receive.active = !muted && keyed;
                self.status_edges.push(Edge {
                    port,
                    generation: work.id(),
                    at_ms,
                    payload: Payload::Peer {
                        id: id.clone(),
                        connection,
                        kind: if keyed { "link.keyed" } else { "link.unkeyed" },
                        value: Some(json!(status)),
                    },
                });
            }
        }
    }

    fn collect_webrtc_status_edges(&mut self) {
        for app in self.applications.iter().filter(|app| app.live()) {
            let Some((keys, generation)) = app.receive_status() else {
                continue;
            };
            if keys.lost() {
                self.status_edges.mark_lost();
            }
            if !keys.pending() {
                continue;
            }
            let Some((_, receive)) = self.runtime.node(&app.port.to_string()).and_then(|node| {
                node.links()
                    .ingress_receive_status()
                    .find(|(id, _)| id.webrtc_binding() == Some(app.binding.uuid()))
            }) else {
                continue;
            };
            let Some(observation) = app.status_observation() else {
                continue;
            };
            let id = format!("webrtc:{}", app.binding);
            for (at_ms, keyed) in std::iter::from_fn(|| keys.next()).take(64) {
                let status = webrtc_peer(&observation, receive.into(), Some(keyed));
                self.status_edges.push(Edge {
                    port: app.port,
                    generation,
                    at_ms,
                    payload: Payload::Peer {
                        id: id.clone(),
                        connection: observation.connection_generation,
                        kind: if keyed { "link.keyed" } else { "link.unkeyed" },
                        value: Some(json!(status)),
                    },
                });
            }
        }
    }

    /// Retire the exact previously acknowledged peer connection.
    pub(super) fn peer_status_disconnected(
        &mut self,
        local: &str,
        remote: &str,
        connection: u64,
        at_ms: u64,
    ) {
        if let (Ok(port), Ok(identity), Some(generation)) = (
            local.parse(),
            PeerIdentity::from_operator(remote),
            self.handoff_owner(local),
        ) {
            self.status_edges.push(Edge {
                port,
                generation,
                at_ms,
                payload: Payload::Peer {
                    id: numeric_peer_id(&identity),
                    connection,
                    kind: "link.disconnected",
                    value: None,
                },
            });
        }
    }

    /// Publish call phases, mute and each qualified receive transition of the live route.
    pub(super) fn collect_phone_status_edges(&mut self, at_ms: u64) {
        let mut current = PhoneObservations::new();
        let mut previous = std::mem::take(&mut self.phone_status);
        let mut generations = BTreeMap::new();
        let emit = |port, generation, at_ms, call: &Call, kind, present: bool| {
            self.status_edges.push(Edge {
                port,
                generation,
                at_ms,
                payload: Payload::Phone {
                    id: call.call_id.clone(),
                    call_generation: call.generation,
                    kind,
                    value: present.then(|| json!(call)),
                },
            });
        };
        for (local, mut call, control) in self.phone_calls.observations_with_control() {
            let Ok(port) = local.parse() else { continue };
            let generation = *generations.entry(port).or_insert_with(|| {
                self.runtime
                    .node(local)?
                    .command_work()
                    .map(|work| work.id())
            });
            let Some(generation) = generation else {
                continue;
            };
            let key = (port, call.call_id.clone());
            let old = previous.remove(&key);
            if let Some((old_generation, old_call)) = &old
                && old_call.generation != call.generation
            {
                emit(
                    port,
                    *old_generation,
                    at_ms,
                    old_call,
                    "phone_patch.call_disconnected",
                    false,
                );
            }
            let last = old
                .as_ref()
                .filter(|(owner, old)| *owner == generation && old.generation == call.generation)
                .map(|(_, old)| old);
            let control = control.filter(|_| call.attached);
            let sampled_active = call.active;
            if let Some(control) = control {
                if old.as_ref().is_some_and(|(owner, old)| {
                    *owner != generation && old.generation == call.generation
                }) {
                    // A retained call can change station owners. Do not relabel
                    // queued observations of the former owner as current.
                    control.discard_receive_status();
                } else {
                    call.active = Some(
                        call.muted != Some(true)
                            && last.and_then(|old| old.active).unwrap_or(false),
                    );
                }
            }
            let kind = match last {
                Some(last) if last.phase == call.phase => {
                    (last.muted != call.muted).then_some(if call.muted == Some(true) {
                        "phone_patch.call_muted"
                    } else {
                        "phone_patch.call_unmuted"
                    })
                }
                _ if call.attached => Some("phone_patch.call_attached"),
                _ if call.authenticated => Some("phone_patch.call_authenticated"),
                _ => Some("phone_patch.call_private"),
            };
            if let Some(kind) = kind {
                emit(port, generation, at_ms, &call, kind, true);
            }
            if let Some(control) = control {
                if control.receive_status_lost() {
                    self.status_edges.mark_lost();
                    control.discard_receive_status();
                    call.active = sampled_active;
                } else {
                    for (at_ms, keyed) in
                        std::iter::from_fn(|| control.next_receive_status()).take(64)
                    {
                        if call.active == Some(keyed) || (keyed && call.muted == Some(true)) {
                            continue;
                        }
                        call.active = Some(keyed);
                        let kind = if keyed {
                            "phone_patch.call_keyed"
                        } else {
                            "phone_patch.call_unkeyed"
                        };
                        emit(port, generation, at_ms, &call, kind, true);
                    }
                }
            }
            current.insert(key, (generation, call));
        }
        for ((port, _), (generation, call)) in previous {
            emit(
                port,
                generation,
                at_ms,
                &call,
                "phone_patch.call_disconnected",
                false,
            );
        }
        self.phone_status = current;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::station::LOCAL;
    use crate::host::tests::{clock, host, pump_until};
    use rpt_advanced_core::{
        command::{Command, LinkAction},
        runtime::dtmf::DigitOperation,
    };
    use rptadv_peer_support::webrtc::{channel::Coordinate, reports::SenderRate};

    #[test]
    fn retained_peer_rows_report_retry_state_without_a_live_media_owner() {
        let peer = PeerIdentity::parse(ProtocolId::EchoLink, "9999").unwrap();
        let mut logical = LinkStatus {
            name: "9999".into(),
            mode: Mode::MONITOR,
            local_only: false,
            permanent: true,
            ended: false,
            retrying: true,
            paused: false,
            due_ms: Some(15_000),
            topology_blocked: false,
        };
        let rx = Receive {
            muted: false,
            active: false,
        };
        let retry = peer_value(&peer, rx, Some(&logical), None);
        assert_eq!(
            (retry.kind, retry.state, retry.mode),
            ("echolink", "retrying", Some("monitor"))
        );
        assert_eq!(retry.direction, Some("outgoing"));
        assert_eq!(retry.permanent, Some(true));
        assert!(retry.connection.is_none() && retry.media.is_none());
        assert_eq!(numeric_peer_id(&peer), "echolink:9999");

        logical.paused = true;
        logical.mode = Mode::LOCAL_MONITOR;
        let paused = peer_value(&peer, rx, Some(&logical), None);
        assert_eq!(
            (paused.state, paused.mode),
            ("paused", Some("local-monitor"))
        );
        logical.paused = false;
        logical.retrying = false;
        logical.ended = true;
        let ended = peer_value(&peer, rx, Some(&logical), None);
        assert_eq!(ended.state, "disconnected");
        assert!(ended.direction.is_none());
    }

    #[test]
    fn live_domain_reports_a_failed_permanent_dial_as_retry_intent() {
        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut host = host();
        let clock = clock();
        let port = LOCAL.parse::<Id>().unwrap();
        let owners = BTreeMap::from([(port, host.handoff_owner(LOCAL).unwrap())]);
        let before = host.live_domain(&owners, clock).unwrap();
        assert!(before.ports[&port].link_retries.is_empty());

        let dial = DigitOperation::new(
            Command {
                action: LinkAction::PermanentTransceive,
                node: "4000".into(),
            },
            None,
        );
        let effect = host.runtime.command(LOCAL, dial, clock, false).unwrap();
        let LinkEffect::Connect(attempt) = effect else {
            panic!("expected an outbound dial");
        };
        assert!(
            !host
                .runtime
                .finish_connect(LOCAL, attempt, false, clock)
                .unwrap()
        );

        let domain = host.live_domain(&owners, clock).unwrap();
        let status = &domain.ports[&port];
        assert!(status.peers.is_empty());
        let [retry] = status.link_retries.as_slice() else {
            panic!("expected one permanent retry");
        };
        assert_eq!(retry.kind, "allstarlink");
        assert_eq!(retry.node.as_deref(), Some("4000"));
        assert_eq!(retry.state, "retrying");
        assert_eq!(retry.direction, Some("outgoing"));
        assert_eq!(retry.mode, Some("transceive"));
        assert_eq!(retry.permanent, Some(true));
        assert!(!retry.receive.active && !retry.receive.muted);
        assert!(retry.connection_generation.is_none() && retry.media.is_none());
        assert!(host.fixture_stop(20));
    }

    #[test]
    fn peer_status_keeps_provider_key_and_muted_station_activity_separate() {
        use crate::link::session::tests::{Input, peer};
        use std::time::{Duration, Instant};

        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut host = host();
        let clock = clock();
        let port = LOCAL.parse::<Id>().unwrap();
        let (io, provider) = peer(8000);
        host.runtime.incoming(LOCAL, "2000", true).unwrap();
        host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock)
            .unwrap();
        let until = |host: &mut Host, ready: &mut dyn FnMut(&Host) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !ready(host) {
                assert!(
                    Instant::now() < deadline,
                    "status observation did not arrive"
                );
                host.pump(clock).unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        until(&mut host, &mut |host| {
            host.peers[0].control.status_connected
        });
        let owner = host.handoff_owner(LOCAL).unwrap();
        let connection = host.peers[0].control.connection_generation();
        let owners = BTreeMap::from([(port, owner)]);
        let initial = host.live_domain(&owners, clock).unwrap();
        let [row] = initial.ports[&port].peers.as_slice() else {
            panic!("expected the acknowledged peer before its first key observation");
        };
        assert_eq!(row.transmit_keyed, None);
        assert!(!row.receive.muted && !row.receive.active);
        let _ = host.status_edges.drain();

        provider
            .lock()
            .unwrap()
            .input
            .push_back(Input::Text(b"!NEWKEY!"));
        let mute = rpt_advanced_core::command_language::prepare_runtime_action(&json!({
            "action": "rx_mute_toggle", "target": "peers", "link_type": "allstarlink"
        }))
        .unwrap();
        for (keyed, muted) in [(false, false), (true, false), (false, true), (true, true)] {
            let reply = host.fixture_peer_reply(LOCAL, "2000").unwrap();
            if reply.rx_muted() != muted {
                let (local, effect) = host
                    .runtime
                    .management_action(port, "operator", &mute, clock)
                    .unwrap();
                host.immediate(&local, effect, clock).unwrap();
                assert_eq!(reply.rx_muted(), muted);
            }
            provider.lock().unwrap().input.push_back(if keyed {
                Input::RadioKey
            } else {
                Input::RadioUnkey
            });
            let mut edge = None;
            until(&mut host, &mut |host| {
                let (lost, edges) = host.status_edges.drain();
                assert!(!lost);
                edge = edges.into_iter().find(|edge| {
                    matches!(
                        &edge.payload,
                        Payload::Peer {
                            kind: "link.keyed" | "link.unkeyed",
                            ..
                        }
                    )
                });
                edge.is_some()
            });
            let edge = edge.unwrap();
            assert_eq!((edge.port, edge.generation), (port, owner));
            let Payload::Peer {
                id,
                connection: observed,
                kind,
                value: Some(value),
            } = edge.payload
            else {
                panic!("expected a published key transition");
            };
            assert_eq!(id, "allstarlink:2000");
            assert_eq!(observed, connection);
            assert_eq!(kind, if keyed { "link.keyed" } else { "link.unkeyed" });
            assert_eq!(value["transmit_keyed"], keyed);
            assert_eq!(value["muted"], muted);
            assert_eq!(value["active"], keyed && !muted);
            let snapshot = host.live_domain(&owners, clock).unwrap();
            let row = &snapshot.ports[&port].peers[0];
            assert_eq!(row.connection, Some(connection));
            assert_eq!(row.transmit_keyed, Some(keyed));
            assert_eq!(row.receive.muted, muted);
            assert_eq!(row.receive.active, keyed && !muted);
        }

        // Hold status collection while the provider reports more transitions than
        // its bounded observation queue can deliver in one control turn.
        {
            let mut provider = provider.lock().unwrap();
            provider
                .input
                .extend((0..32).flat_map(|_| [Input::RadioUnkey, Input::RadioKey]));
            provider.input.push_back(Input::RadioUnkey);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !provider.lock().unwrap().input.is_empty()
            || host.peers[0].control.receive_status_key() != Some(false)
        {
            assert!(
                Instant::now() < deadline,
                "provider did not report last unkey"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        host.collect_peer_status_edges();
        let (lost, queued) = host.status_edges.drain();
        assert!(lost);
        assert_eq!(queued.len(), 64);
        for pair in queued.chunks_exact(2) {
            assert!(matches!(
                &pair[0].payload,
                Payload::Peer {
                    kind: "link.unkeyed",
                    ..
                }
            ));
            assert!(matches!(
                &pair[1].payload,
                Payload::Peer {
                    kind: "link.keyed",
                    ..
                }
            ));
        }
        let snapshot = host.live_domain(&owners, clock).unwrap();
        let row = &snapshot.ports[&port].peers[0];
        assert_eq!(row.transmit_keyed, Some(false));
        assert!(!row.receive.active);
        host.collect_peer_status_edges();
        let (lost, queued) = host.status_edges.drain();
        assert!(!lost && queued.is_empty());

        host.detach(LOCAL, "2000", clock.now_ms);
        let retired = host.live_domain(&owners, clock).unwrap();
        assert!(retired.ports[&port].peers.is_empty());
        assert!(retired.ports[&port].link_meters.is_empty());
        assert!(host.fixture_stop(20));
    }

    #[test]
    fn status_keeps_each_link_key_mute_and_meter_owner_separate() {
        use crate::{
            fixture::station::{self, SECOND_LOCAL},
            link::session::tests::{Input, peer},
            media::text::tests::preparer,
        };
        use rpt_advanced_core::config::resources::candidate::ResourceKind as Kind;
        use std::time::{Duration, Instant};

        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let stations = [(SECOND_LOCAL, "1001", "usb2"), (LOCAL, "1000", "usb")];
        let ports = stations.map(|(local, node, _)| (local, node, json!({})));
        let resources: Vec<_> = stations
            .into_iter()
            .flat_map(|(local, node, device)| {
                [
                    (
                        local,
                        Kind::Interface,
                        "",
                        json!({"audio":{"device_identifier": device}}),
                    ),
                    (
                        local,
                        Kind::Allstarlink,
                        "",
                        json!({"enabled": true, "node_number": node.parse::<u64>().unwrap()}),
                    ),
                ]
            })
            .collect();
        let clock = clock();
        let mut host = Host::fixture_start(
            station::prepare(&ports, &resources),
            preparer(Arc::default()),
            crate::host::tests::services(),
            Instant::now(),
            clock,
        )
        .unwrap();

        // Admit the same node to a physically different port first. A lookup
        // keyed only by the remote number would choose that port's meters.
        let remote = "3000";
        let providers = stations.map(|(local, _, _)| {
            let (io, provider) = peer(8000);
            host.runtime.incoming(local, remote, true).unwrap();
            host.attach_peer(local, remote, Mode::TRANSCEIVE, io, clock)
                .unwrap();
            provider
        });
        let until = |host: &mut Host, ready: &dyn Fn(&Host) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !ready(host) {
                assert!(Instant::now() < deadline, "peer status did not arrive");
                host.pump(clock).unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        until(&mut host, &|host| {
            host.peers
                .iter()
                .all(|owner| owner.control.status_connected)
        });

        let mute = rpt_advanced_core::command_language::prepare_runtime_action(&json!({
            "action": "rx_mute_toggle", "target": "peer", "parameter": remote
        }))
        .unwrap();
        let (local, effect) = host
            .runtime
            .management_action(LOCAL.parse().unwrap(), "operator", &mute, clock)
            .unwrap();
        host.immediate(&local, effect, clock).unwrap();

        for provider in providers {
            provider
                .lock()
                .unwrap()
                .input
                .extend([Input::Text(b"!NEWKEY!"), Input::RadioKey]);
        }
        until(&mut host, &|host| {
            host.peers
                .iter()
                .all(|owner| owner.control.receive_status_key() == Some(true))
        });

        let owners = stations
            .into_iter()
            .map(|(local, _, _)| (local.parse().unwrap(), host.handoff_owner(local).unwrap()))
            .collect();
        let snapshot = host.live_domain(&owners, clock).unwrap();
        for (local, muted) in [(SECOND_LOCAL, false), (LOCAL, true)] {
            let port = &snapshot.ports[&local.parse::<Id>().unwrap()];
            let [row] = port.peers.as_slice() else {
                panic!("expected one live peer belonging to {local}");
            };
            let owner = host.peers.iter().find(|peer| peer.local == local).unwrap();
            let connection = owner.control.connection_generation();
            assert_eq!(row.node.as_deref(), Some(remote));
            assert_eq!(row.connection, Some(connection));
            assert_eq!(row.transmit_keyed, Some(true));
            assert_eq!(row.receive.muted, muted);
            assert_eq!(row.receive.active, !muted);
            assert_eq!(port.link_meters.len(), 1);
            assert!(
                port.link_meters
                    .contains_key(&(format!("allstarlink:{remote}"), connection))
            );
        }
        assert!(host.fixture_stop(20));
    }

    #[test]
    fn private_call_status_requires_a_selected_station_owner() {
        use crate::{
            fixture::station::SECOND_LOCAL,
            link::session::tests::{private_phone_peer_on, private_phone_peer_with_call},
        };

        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut host = host();
        let clock = clock();
        let port = LOCAL.parse::<Id>().unwrap();
        let owners = BTreeMap::from([(port, host.handoff_owner(LOCAL).unwrap())]);
        let (io, _) = private_phone_peer_on(LOCAL);
        let source = host.phone_calls.admit(io, clock.now_ms).unwrap();
        let waiting = [
            (SECOND_LOCAL, b"112233445566778899aabbccddeeff00", 10),
            ("1000", b"112233445566778899aabbccddeeff01", 11),
        ]
        .map(|(local, id, generation)| {
            // A legacy provider can supply the registered station key, but only
            // the canonical UUID can own a public call record or an edge.
            assert!(host.handoff_owner(local).is_none());
            let (io, peer) = private_phone_peer_with_call(local, id, generation);
            (host.phone_calls.admit(io, clock.now_ms).unwrap(), peer)
        });

        host.collect_phone_status_edges(clock.now_ms);
        let (lost, edges) = host.status_edges.drain();
        assert!(!lost);
        let [edge] = edges.as_slice() else {
            panic!("only the call on a published port can emit a status edge");
        };
        assert_eq!((edge.port, edge.generation), (port, owners[&port]));
        assert!(
            matches!(&edge.payload, Payload::Phone { id, kind: "phone_patch.call_private", .. }
            if *id == source.call_id().to_string())
        );

        let active = host.live_domain(&owners, clock).unwrap();
        let [call] = active.ports[&port].calls.as_slice() else {
            panic!("expected one admitted private call");
        };
        assert_eq!(call.call_id, source.call_id().to_string());
        assert_eq!(call.generation, source.call_generation());
        assert_eq!(call.phase, "private");
        assert!(active.ports[&port].call_meters.is_empty());

        let unselected = host.live_domain(&BTreeMap::new(), clock).unwrap();
        assert!(unselected.ports.is_empty());
        for (unowned, peer) in waiting {
            assert_eq!(peer.lock().unwrap().drops, 0);
            assert!(host.retire_phone(&unowned));
            assert_eq!(peer.lock().unwrap().drops, 1);
        }
        assert!(host.status_edges.drain().1.is_empty());
        assert!(host.retire_phone(&source));
        let retired = host.live_domain(&owners, clock).unwrap();
        assert!(retired.ports[&port].calls.is_empty());
        assert!(retired.ports[&port].call_meters.is_empty());
        assert!(host.fixture_stop(20));
    }

    #[test]
    fn webrtc_status_keeps_key_edges_when_observation_is_busy_and_reports_overflow() {
        use crate::{host::webrtc::PortAdmission, link::session::status::ReceiveStatus};
        use std::{
            sync::{Arc, Mutex, atomic::AtomicBool},
            time::{Duration, Instant},
        };

        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut host = host();
        let clock = clock();
        let port = LOCAL.parse::<Id>().unwrap();
        let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
        let generation = owner.id();
        let binding: Id = "00000000-0000-4000-8000-000000000003".parse().unwrap();
        let keys = Arc::new(ReceiveStatus::unkeyed());
        let observation = Arc::new(Mutex::new(WebRtcObservation {
            binding,
            connection_generation: 2,
            transceive: true,
            graph_generation: 0,
            anchor: None,
            codec_input: None,
            decoded: None,
            ingress: None,
            sender_rate: None,
            receiver_quality: Vec::new(),
        }));
        let mut routes = host
            .attach_webrtc(
                PortAdmission {
                    port,
                    session: "00000000-0000-4000-8000-000000000004".parse().unwrap(),
                    transceive: true,
                    keys: Some(Arc::clone(&keys)),
                    closed: Arc::new(AtomicBool::new(false)),
                    observation: Arc::clone(&observation),
                },
                owner,
                clock,
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let endpoint = loop {
            if let Some(endpoint) = routes.take() {
                break endpoint;
            }
            assert!(Instant::now() < deadline, "WebRTC graph was not offered");
            host.pump(clock).unwrap();
            std::thread::sleep(Duration::from_millis(1));
        };
        host.pump(clock).unwrap();
        assert!(endpoint.admitted());
        assert_ne!(observation.lock().unwrap().graph_generation, 0);
        let _ = host.status_edges.drain();

        // The transport observation latch keeps the newest key independently of
        // its bounded edge queue, even while a media observation is being updated.
        for index in 0..65u64 {
            keys.observe(11 + index, index % 2 == 0);
        }
        {
            let _media_writer = observation.lock().unwrap();
            host.collect_peer_status_edges();
            let (lost, queued) = host.status_edges.drain();
            assert!(lost);
            assert!(queued.is_empty());
            assert!(keys.pending());
        }

        host.collect_peer_status_edges();
        let (lost, queued) = host.status_edges.drain();
        assert!(!lost);
        assert_eq!(queued.len(), 64);
        for (index, edge) in queued.into_iter().enumerate() {
            assert_eq!((edge.port, edge.generation), (port, generation));
            assert_eq!(edge.at_ms, 11 + index as u64);
            let Payload::Peer {
                id,
                connection,
                kind,
                value: Some(value),
            } = edge.payload
            else {
                panic!("expected the admitted WebRTC key observation");
            };
            let keyed = index % 2 == 0;
            assert_eq!(id, format!("webrtc:{binding}"));
            assert_eq!(connection, 2);
            assert_eq!(kind, if keyed { "link.keyed" } else { "link.unkeyed" });
            assert_eq!(value["transmit_keyed"], keyed);
        }
        assert!(!keys.pending());
        host.collect_peer_status_edges();
        assert!(host.status_edges.drain().1.is_empty());

        let snapshot = host
            .live_domain(&[(port, generation)].into(), clock)
            .unwrap();
        let peer = snapshot.ports[&port]
            .peers
            .iter()
            .find(|peer| peer.kind == "webrtc")
            .unwrap();
        assert_eq!(peer.transmit_keyed, Some(true));
        assert!(!peer.receive.active);

        drop(endpoint);
        drop(routes);
        pump_until(&mut host, |host| {
            host.applications.is_empty()
                && host
                    .runtime
                    .status(clock.now_ms)
                    .iter()
                    .all(|(_, status)| status.retiring.is_none())
        });
        host.fixture_reload(crate::fixture::station::prepare(&[], &[]), clock)
            .unwrap();
        assert!(host.runtime.node(LOCAL).is_none());
        let _ = host.status_edges.drain();
        keys.observe(200, false);
        assert!(keys.pending());
        host.collect_peer_status_edges();
        assert!(host.status_edges.drain().1.is_empty());

        assert!(host.fixture_stop(20));
    }

    #[test]
    fn webrtc_peer_only_exposes_clock_telemetry_when_observed() {
        let binding: Id = "00000000-0000-4000-8000-000000000003".parse().unwrap();
        let mut observation = WebRtcObservation {
            binding,
            connection_generation: u64::MAX,
            transceive: false,
            graph_generation: 4,
            anchor: None,
            codec_input: None,
            decoded: None,
            ingress: None,
            sender_rate: None,
            receiver_quality: Vec::new(),
        };
        let rx = Receive {
            muted: false,
            active: false,
        };
        let listening = webrtc_peer(&observation, rx, None);
        assert_eq!(listening.mode, Some("listen"));
        assert!(listening.media.is_none());
        assert!(listening.transmit_keyed.is_none());

        observation.transceive = true;
        observation.sender_rate = Some(SenderRate {
            ssrc: 3,
            rtp_ticks: Coordinate(960),
            sender_elapsed_ns: Coordinate(20_000_000),
            receiver_elapsed_ns: Coordinate(20_000_000),
        });
        let transceiver = webrtc_peer(&observation, rx, Some(false));
        let published = serde_json::to_value(transceiver).unwrap();
        assert_eq!(published["mode"], "transceive");
        assert_eq!(published["transmit_keyed"], false);
        assert_eq!(published["connection_generation"], u64::MAX.to_string());
        assert_eq!(published["media_binding"], binding.to_string());
        assert_eq!(
            published["media"]["sender_relative_clock"]["rtp_ticks"],
            "960"
        );
        assert_eq!(
            published["media"]["receiver_quality_origin"],
            "authenticated_peer_report"
        );
    }
}

//! Explicit standalone selection only, off the audio executor. The station
//! retains activation policy, directory text decisions, QSO and PCM authority.
//! Every effect consumes the connection. An interrupted operation requires
//! reconciliation and a fresh selection, never a retry on the retired stream.
pub(super) use gateway_pcm as pcm;
pub use rptadv_echo_ipc::{
    Attachment, Binding, Call, Direct, Finish, Identity, Operation, Reply, Status,
};
use rptadv_echo_ipc::{CredentialSpans, Decision, Grant, LIMIT, Proposal, Request, SOCKET, encode};
use rptadv_station_ipc::Channel;
use std::{
    io::{self, ErrorKind},
    os::fd::AsFd,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{net::UnixStream, time::timeout};
use uuid::Uuid;

mod account;
mod adoption;
mod owner;
pub(super) mod qso;
pub(super) use adoption::Frontend;
#[cfg(test)]
mod adoption_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) fn with_attached_fixture(
    source: Option<std::net::SocketAddrV4>,
    visit: impl FnOnce(Box<qso::Peer>),
) {
    with_attached_lease(source, |peer, _| visit(peer));
}

#[cfg(test)]
fn with_attached_lease(
    source: Option<std::net::SocketAddrV4>,
    visit: impl FnOnce(Box<qso::Peer>, &qso::Lease),
) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let sdk = tests::sdk();
            let mut call = tests::outbound();
            call.remote = u32::MAX;
            call.generation = 4;
            call.inbound = source.is_some();
            let grant = Grant {
                station: Uuid::new_v4(),
                worker: Uuid::new_v4(),
                sequence: 7,
            };
            let medium = pcm_grant(call, grant);
            let (station, worker) = UnixStream::pair().unwrap();
            let offer = sdk.offer(station.as_fd(), &medium).unwrap();
            let _worker = sdk.accept_offer(worker.as_fd(), &medium).unwrap();
            let (mut pump, mut audio) = offer.confirm().unwrap();
            let window = pump.claim_lease(&mut audio).unwrap();
            let events = pump.open_events().unwrap();
            let (peer, lease, task, _reports) = qso::Peer::new(
                call,
                Endpoint {
                    sdk,
                    attachment: Attachment {
                        endpoint: call.endpoint,
                        sequence: grant.sequence,
                    },
                    grant: medium,
                    pump,
                    audio,
                    window,
                    events,
                    identity: Identity {
                        text: true,
                        node: call.remote,
                        generation: 9,
                        callsign: "W1XYZ-R".into(),
                        source,
                    },
                },
            );
            visit(peer, &lease);
            assert!(lease.revoked());
            task.abort();
        });
}

/// Inert station owner. Only an explicit selection opens a socket.
#[derive(Clone)]
pub struct Gateway {
    path: PathBuf,
    uid: u32,
    pid: i32,
    station: Uuid,
    previous: Option<Uuid>,
    sdk: pcm::Sdk,
}

/// Authenticated EchoLink process. Observe an active row within each 15 second
/// lease. Idle loss retires the complete selection.
pub struct Session {
    owner: Gateway,
    channel: Channel<LIMIT>,
    worker: Uuid,
    sequence: u64,
}

impl Gateway {
    /// Use only the protected systemd socket and the installed versioned SDK.
    pub fn systemd() -> io::Result<Self> {
        // SAFETY: the package floor guarantees this dynamic provider's v1 ABI.
        let sdk = unsafe { pcm::Sdk::load_verified(Path::new("librptadv_gateway_pcm.so.1")) }?;
        sdk.require_worker()?;
        Ok(Self {
            path: SOCKET.into(),
            uid: 0,
            pid: 1,
            station: Uuid::new_v4(),
            previous: None,
            sdk,
        })
    }

    /// Verify the peer and fresh worker incarnation before disclosing settings.
    pub async fn connect(self) -> io::Result<Session> {
        timeout(Duration::from_secs(2), async {
            let stream = UnixStream::connect(&self.path).await?;
            let mut channel = Channel::connect(stream, self.uid, Some(self.pid)).await?;
            let hello = channel.receive().await?;
            let worker = hello["worker"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or(ErrorKind::InvalidData)?;
            if worker.is_nil()
                || self.previous == Some(worker)
                || hello != serde_json::json!({"worker":worker})
            {
                return Err(ErrorKind::InvalidData.into());
            }
            Ok(Session {
                owner: self,
                channel,
                worker,
                sequence: 0,
            })
        })
        .await?
    }
}

/// A station-authorized 8 kHz Direct stream. Run the worker on a separate
/// async task and revoke that task before releasing or replacing this QSO.
pub struct Endpoint {
    /// Exact selection for release and finite playout completion.
    pub attachment: Attachment,
    /// Validated native QSO generation and directory identity.
    pub identity: Identity,
    /// Async socket owner. Termination retires this attachment permanently.
    pub pump: pcm::Pump,
    /// The verified media SDK retaining the platform library for this endpoint.
    pub sdk: pcm::Sdk,
    /// Original transfer identity and local control-side renewal authority.
    pub grant: pcm::PcmGrant,
    /// Revoked automatically on either PCM owner's exit.
    pub window: pcm::Lease,
    /// Lock-free PCM. Publish full 640-frame packets in the station timebase.
    pub audio: pcm::Audio,
    /// Provider acceptance and selected key edges. Neither grants local transmit.
    pub events: pcm::Events,
}

impl Session {
    fn next_grant(&mut self) -> io::Result<Grant> {
        self.sequence = self.sequence.checked_add(1).ok_or(ErrorKind::InvalidData)?;
        Ok(Grant {
            worker: self.worker,
            station: self.owner.station,
            sequence: self.sequence,
        })
    }

    /// Dial, or listen once on an exact active account. Consult station policy
    /// using the provider's actual identity before transferring a PCM descriptor.
    /// A refusal returns no endpoint. Lost authority retires the entire session.
    pub async fn call(
        self,
        call: Call,
        authorize: impl FnOnce(&Identity) -> bool,
    ) -> io::Result<(Self, Option<Endpoint>)> {
        self.negotiate(call, false, authorize).await
    }

    async fn negotiate(
        mut self,
        mut call: Call,
        discover: bool,
        authorize: impl FnOnce(&Identity) -> bool,
    ) -> io::Result<(Self, Option<Endpoint>)> {
        if call.endpoint.is_nil()
            || call.generation == 0
            || (!discover && call.remote == 0)
            || !(1..=600_000_000_000)
                .contains(&call.expires.saturating_sub(self.owner.sdk.now_ns()))
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        timeout(Duration::from_secs(14), async move {
            let grant = self.next_grant()?;
            let request = Request {
                grant,
                op: if discover {
                    Operation::Listen {
                        key: call.key,
                        generation: call.generation,
                        endpoint: call.endpoint,
                        expires: call.expires,
                    }
                } else {
                    Operation::Call(call)
                },
            };
            let frame = encode(&request, CredentialSpans::default())?;
            self.channel.send_bytes(&frame).await?;
            let proposal: Proposal = serde_json::from_slice(&self.channel.receive_bytes().await?)?;
            if discover {
                call.remote = proposal.peer.as_ref().map_or(0, |identity| identity.node);
            }
            if proposal.grant != grant || proposal.call != call {
                return Err(ErrorKind::InvalidData.into());
            }
            let Some(identity) = proposal.peer.clone() else {
                return Ok((self, None));
            };
            if identity.node == 0
                || identity.node != call.remote
                || identity.generation == 0
                || !(1..=15).contains(&identity.callsign.len())
                || !identity.callsign.bytes().all(|b| b.is_ascii_graphic())
                || identity.source.is_some() != call.inbound
                || identity.source.is_some_and(|addr| {
                    (addr.port() == 0) != call.key.proxy_credential_version.is_some()
                        || addr.ip().is_unspecified()
                        || addr.ip().is_multicast()
                        || addr.ip().is_broadcast()
                })
            {
                return Err(ErrorKind::InvalidData.into());
            }
            let allow = authorize(&identity);
            self.channel.send(&Decision { proposal, allow }).await?;
            let medium = pcm_grant(call, grant);
            let offer = allow
                .then(|| self.owner.sdk.offer(self.channel.as_ref().as_fd(), &medium))
                .transpose()?;
            let reply: Reply = serde_json::from_slice(&self.channel.receive_bytes().await?)?;
            if reply.grant != grant || reply.observation.is_some() {
                return Err(ErrorKind::InvalidData.into());
            }
            let endpoint = match (reply.status, offer) {
                (Status::Refused, _) => None,
                (Status::Accepted, Some(offer)) => {
                    let (mut pump, mut audio) = offer.confirm()?;
                    let window = pump.claim_lease(&mut audio)?;
                    let events = pump.open_events()?;
                    Some(Endpoint {
                        grant: medium,
                        sdk: self.owner.sdk.clone(),
                        window,
                        attachment: Attachment {
                            endpoint: call.endpoint,
                            sequence: grant.sequence,
                        },
                        identity,
                        pump,
                        audio,
                        events,
                    })
                }
                _ => return Err(ErrorKind::InvalidData.into()),
            };
            Ok((self, endpoint))
        })
        .await?
    }
    /// Submit one station-authorized operation. Only Row accepts a credential.
    /// A matching refusal retains the session for an explicit reverse or finish.
    /// Withdraw separately to retire the session and recover its station owner.
    pub async fn command(
        self,
        op: Operation,
        credentials: CredentialSpans<'_>,
    ) -> io::Result<(Self, Reply)> {
        if matches!(
            op,
            Operation::Withdraw | Operation::Call(_) | Operation::Listen { .. }
        ) {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.exchange(op, credentials).await
    }

    async fn exchange(
        mut self,
        op: Operation,
        credentials: CredentialSpans<'_>,
    ) -> io::Result<(Self, Reply)> {
        let grant = self.next_grant()?;
        let observe = matches!(op, Operation::Observe(_) | Operation::Inspect { .. });
        let release = matches!(op, Operation::Release(_));
        let endpoint = match op {
            Operation::Inspect { attachment: id, .. } | Operation::Release(id) => Some(id),
            _ => None,
        };
        let request = Request { grant, op };
        // Native lifecycle has a ten second off-executor deadline. The two
        // additional seconds allow the matching receipt to be serialized.
        let reply: Reply = timeout(Duration::from_secs(12), async {
            {
                let frame = encode(&request, credentials)?;
                self.channel.send_bytes(&frame).await?;
            }
            Ok::<_, io::Error>(serde_json::from_slice(
                &self.channel.receive_bytes().await?,
            )?)
        })
        .await??;
        if reply.grant != grant {
            return Err(ErrorKind::InvalidData.into());
        }
        match (&reply.status, &reply.observation) {
            (Status::Refused, None) => {}
            (Status::Accepted, None) if !observe => {}
            (Status::Observed, Some(record))
                if (observe || release)
                    && record.endpoint == endpoint
                    && record.generation != 0
                    && matches!(record.state, 1..=3) => {}
            _ => return Err(ErrorKind::InvalidData.into()),
        }
        Ok((self, reply))
    }

    /// Confirm native logout and owner drain before reuse of the station.
    pub async fn withdraw(self) -> io::Result<Gateway> {
        let (session, receipt) = self
            .exchange(Operation::Withdraw, CredentialSpans::default())
            .await?;
        if receipt.status != Status::Accepted {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(Gateway {
            previous: Some(session.worker),
            sdk: session.owner.sdk,
            ..session.owner
        })
    }
}

fn pcm_grant(call: Call, grant: Grant) -> pcm::PcmGrant {
    pcm::PcmGrant {
        station: *grant.station.as_bytes(),
        worker: *grant.worker.as_bytes(),
        endpoint: *call.endpoint.as_bytes(),
        generation: grant.sequence,
        downlink: 0,
        uplink: 0,
        rate: 8000,
        expires: call.expires,
    }
}

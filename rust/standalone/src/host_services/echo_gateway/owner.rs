//! One off-executor owner for the EchoLink control channel. Only confirmed account
//! material can be replayed. A replacement connection always needs a new grant.
use super::{
    Binding, Call, Gateway, Operation, Session, Status, Uuid,
    account::Account,
    adoption::Entry,
    pcm,
    qso::{Lease, Peer},
};
use crate::host_services::{echo, incoming_claimed};
use rptadv_station_ipc::Activations;
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

pub(super) type Writes = Vec<(u32, Arc<Account>)>;
pub(super) type Visible = Arc<Mutex<BTreeMap<Uuid, (Binding, echo::AccountObservation, Uuid)>>>;
type Inventory = BTreeMap<Uuid, Arc<Account>>;

// Keep the first retry prompt. If that connection fails, the old worker
// may still occupy the only socket slot. Space the last three retries
// across the 20 s watchdog and 2 s abort period without sleeping here.
fn retry_delay(had_session: bool) -> Duration {
    if had_session {
        Duration::from_millis(500)
    } else {
        Duration::from_secs(8)
    }
}

pub(super) struct Dial {
    pub key: Binding,
    pub worker: Uuid,
    pub generation: u64,
    pub remote: u32,
    pub reply: mpsc::SyncSender<Box<Peer>>,
    pub cancelled: Arc<AtomicBool>,
}
struct Live {
    generation: u64,
    publish: rptadv_echo_ipc::exchange::Writer<echo::PeerObservation>,
    grant: pcm::PcmGrant,
    remote: u32,
    window: pcm::Lease,
    lease: Arc<Lease>,
    task: tokio::task::AbortHandle,
}
impl Drop for Live {
    fn drop(&mut self) {
        self.lease.revoke();
        self.task.abort();
    }
}
pub(super) struct Phase {
    pub attempt: u64,
    pub number: u32,
    pub writes: Writes,
    pub ack: mpsc::SyncSender<bool>,
}

pub(super) struct Owner {
    activations: Activations,
    gateway: Gateway,
    visible: Visible,
    session: Option<Session>,
    basis: u64,
    active: Inventory,
    next: Option<Inventory>,
    published: bool,
    opened: bool,
    live: BTreeMap<super::Attachment, Live>,
    incoming: Entry,
    admitting: Option<tokio::task::JoinHandle<()>>,
    cursor: usize,
}
fn peer_snapshot(snapshot: serde_json::Value, transport: u32) -> io::Result<echo::PeerObservation> {
    let raw: echo::PeerObservation = serde_json::from_value(snapshot)?;
    if raw.abi_version != 1
        || raw.struct_size as usize != size_of_val(&raw)
        || raw.transport != transport
        || raw.state > 3
        || raw.first_cause > 6
        || raw.codec > 1
        || raw.raw_receiving > 1
        || raw.selected > 1
    {
        return Err(ErrorKind::InvalidData.into());
    }

    Ok(raw)
}
fn terminal_snapshot(
    report: rptadv_echo_ipc::Observation,
    generation: u64,
    transport: u32,
) -> Option<echo::PeerObservation> {
    if report.generation != generation
        || report.text.is_some()
        || report.connected.is_some()
        || report.finish.is_some()
    {
        return None;
    }
    let raw = peer_snapshot(report.native?, transport).ok()?;
    (raw.state >= 2 && raw.first_cause != 0).then_some(raw)
}
impl Owner {
    pub(super) fn new(gateway: Gateway, visible: Visible, incoming: Entry) -> Self {
        Self {
            activations: Activations::default(),
            gateway,
            visible,
            session: None,
            basis: 0,
            active: Inventory::new(),
            next: None,
            published: false,
            opened: false,
            live: BTreeMap::new(),
            incoming,
            admitting: None,
            cursor: 0,
        }
    }

    fn retire(&mut self) {
        self.live.clear();
        self.session = None;
        self.visible.lock().unwrap().clear();
    }

    async fn send(
        &mut self,
        op: Operation,
        account: Option<&Account>,
    ) -> io::Result<Option<rptadv_echo_ipc::Observation>> {
        let handle = self.session.take().ok_or(ErrorKind::NotConnected)?;
        let (session, reply) = handle
            .command(
                op,
                account.map_or_else(Default::default, |a| a.credentials()),
            )
            .await?;
        self.session = Some(session);
        if reply.status == Status::Refused {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(reply.observation)
    }
    async fn select(&mut self, attempt: u64, basis: u64, writes: &Writes) -> io::Result<()> {
        self.send(Operation::Begin { attempt, basis }, None).await?;
        self.opened = true;
        for (role, row) in writes {
            self.send(
                Operation::Row {
                    attempt,
                    key: row.key,
                    role: *role,
                    jitter: row.jitter,
                    settings: Box::new(row.settings.clone()),
                },
                Some(row),
            )
            .await?;
        }
        self.send(Operation::Step { attempt, phase: 1 }, None)
            .await?;
        Ok(())
    }
    /// A replacement worker starts with no selections. Never replay a dial,
    /// a candidate row, a pending QSO, a source disposition or a PCM grant.
    async fn reconnect(&mut self) -> io::Result<()> {
        if self.session.is_some() {
            return Ok(());
        }
        let now = tokio::time::Instant::now();
        if self.activations.earliest(now) > now {
            // Control requests may be waiting. Never sleep on their behalf.
            return Err(ErrorKind::WouldBlock.into());
        }
        self.activations.record(now);
        let session = self.gateway.clone().connect().await?;
        self.gateway.previous = Some(session.worker);
        self.session = Some(session);
        self.opened = false;
        if self.active.is_empty() {
            return Ok(());
        }
        let rows = self.active.values().map(|row| (1, row.clone())).collect();
        self.select(self.basis, 0, &rows).await?;
        for phase in [2, 4] {
            self.send(
                Operation::Step {
                    attempt: self.basis,
                    phase,
                },
                None,
            )
            .await?;
        }
        self.opened = false;
        Ok(())
    }

    async fn transition(&mut self, attempt: u64, number: u32, writes: Writes) -> io::Result<()> {
        // An empty selection is a local no-op, not a reason to activate
        // the external provider. In particular the generic host can settle
        // the first empty journal after startup with no worker credentials.
        if self.active.is_empty() && self.session.is_none() && !self.opened {
            if number == 1 && writes.is_empty() {
                self.next = Some(Inventory::new());
                self.published = false;
                return Ok(());
            }
            if self.next.as_ref().is_some_and(Inventory::is_empty) {
                match number {
                    2 => self.published = true,
                    3 => self.published = false,
                    4 => {
                        if self.published {
                            self.basis = attempt;
                        }
                        self.next = None;
                        self.published = false;
                    }
                    _ => return Err(ErrorKind::InvalidInput.into()),
                }
                return Ok(());
            }
        }
        if number == 1 {
            self.reconnect().await.inspect_err(|_| self.retire())?;
            let mut next = self.active.clone();
            for (role, a) in &writes {
                if *role == 3 {
                    next.remove(&a.key.port);
                } else {
                    next.insert(a.key.port, a.clone());
                }
            }
            self.next = Some(next);
            self.published = false;
            // A freshly connected owner with no active accounts starts at zero.
            let basis = if self.active.is_empty() {
                0
            } else {
                self.basis
            };
            return self.select(attempt, basis, &writes).await;
        }
        if number == 2 {
            self.send(Operation::Step { attempt, phase: 2 }, None)
                .await?;
            self.published = true;
            return Ok(());
        }
        if number == 3 {
            self.published = false;
        }
        if self.opened {
            // Losing the remote journal cannot confirm inverse or finish.
            // Preserve uncertainty rather than acknowledging an unverified rollback.
            self.send(
                Operation::Step {
                    attempt,
                    phase: number,
                },
                None,
            )
            .await?;
        }
        if number == 4 {
            self.opened = false;
            if let Some(next) = self.next.take().filter(|_| self.published) {
                self.active = next;
                self.basis = attempt;
                self.visible.lock().unwrap().retain(|port, (key, _, _)| {
                    self.active.get(port).is_some_and(|row| row.key == *key)
                });
            }
            self.published = false;
            if self.active.is_empty() {
                if let Some(session) = self.session.take() {
                    let _ = session.withdraw().await;
                }
            }
        }
        Ok(())
    }
    fn attach(&mut self, call: Call, endpoint: super::Endpoint) -> Box<Peer> {
        let window = endpoint.window.clone();
        let grant = endpoint.grant;
        let (peer, lease, task, publish) = Peer::new(call, endpoint);
        self.live.insert(
            lease.id,
            Live {
                remote: peer.identity.node,
                generation: call.generation,
                publish,
                window,
                grant,
                lease,
                task,
            },
        );
        peer
    }
    /// A new attachment has only a short starting grant. Extend a confirmed
    /// endpoint over authenticated control, never by dispatching more PCM.
    async fn renew(&mut self, id: super::Attachment) -> io::Result<()> {
        let Some(live) = self.live.get(&id) else {
            return Ok(());
        };
        let now = self.gateway.sdk.now_ns();
        let until = live.window.expires();
        if until <= now || until > now + 60_000_000_000 {
            return Ok(());
        }
        let lease = live.lease.clone();
        let window = live.window.clone();
        let next = pcm::PcmGrant {
            expires: now + 600_000_000_000,
            ..live.grant
        };
        let command = Operation::Renew {
            attachment: lease.id,
            expires: next.expires,
        };
        match self.send(command, None).await {
            Ok(_) => {
                if window.renew(self.gateway.sdk.now_ns(), &next).is_err() {
                    lease.revoke();
                }
            }
            Err(e) if e.kind() == ErrorKind::PermissionDenied => lease.revoke(),
            Err(e) => return Err(e),
        }
        Ok(())
    }
    async fn dial(&mut self, attempt: Dial) -> io::Result<()> {
        if self
            .live
            .values()
            .any(|l| l.lease.key == attempt.key && l.remote == attempt.remote)
            || self.next.is_some()
            || attempt.cancelled.load(Ordering::Acquire)
        {
            return Ok(());
        }
        let Dial {
            key,
            generation,
            remote,
            worker,
            reply,
            cancelled,
        } = attempt;
        if !self.visible.lock().unwrap().get(&key.port).is_some_and(
            |(current, info, incarnation)| {
                *current == key
                    && *incarnation == worker
                    && info.generation == generation
                    && info.registered == 1
                    && info.fresh == 1
            },
        ) {
            return Ok(());
        }
        let call = Call {
            key,
            generation,
            remote,
            inbound: false,
            endpoint: Uuid::new_v4(),
            expires: self.gateway.sdk.now_ns() + 30_000_000_000,
        };
        let handle = self.session.take().ok_or(ErrorKind::NotConnected)?;
        let (session, endpoint) = handle
            .call(call, |_| !cancelled.load(Ordering::Acquire))
            .await?;
        self.session = Some(session);
        if let Some(endpoint) = endpoint {
            let peer = self.attach(call, endpoint);
            let _ = reply.send(peer);
        }
        Ok(())
    }

    /// At most one outstanding Product admission. A listen is scoped to a single
    /// current Direct generation and cannot name a wildcard remote to dial.
    async fn listen(&mut self, closing: &Arc<AtomicBool>) -> io::Result<()> {
        if self
            .admitting
            .as_ref()
            .is_some_and(|job| !job.is_finished())
        {
            return Ok(());
        }
        let (key, info, worker) = {
            let snapshot = self.visible.lock().unwrap();
            let Some(row) = snapshot.values().nth(self.cursor % snapshot.len().max(1)) else {
                return Ok(());
            };
            self.cursor = self.cursor.wrapping_add(1);
            *row
        };
        if info.fresh != 1 || info.registered != 1 {
            return Ok(());
        }
        let call = Call {
            key,
            generation: info.generation,
            remote: 0,
            inbound: true,
            endpoint: Uuid::new_v4(),
            expires: self.gateway.sdk.now_ns() + 30_000_000_000,
        };
        let handle = self.session.take().ok_or(ErrorKind::NotConnected)?;
        let current = handle.worker == worker;
        let (session, endpoint) = tokio::time::timeout(
            Duration::from_secs(2),
            handle.negotiate(call, true, |_| current && !closing.load(Ordering::Acquire)),
        )
        .await??;
        self.session = Some(session);
        if let Some(endpoint) = endpoint {
            let peer = self.attach(call, endpoint);
            let incoming = self.incoming;
            let closing = closing.clone();
            // Engine::run may await the serialized Product host. Keep both
            // control and PCM responsive. Dropping the actor runtime joins
            // this bounded admission before Product can unload its callbacks.
            self.admitting = Some(tokio::task::spawn_blocking(move || {
                if !closing.load(Ordering::Acquire) {
                    unsafe { incoming_claimed(incoming, peer) }
                }
            }));
        }
        Ok(())
    }
    async fn inspect(&mut self, lease: &Lease, generation: u64) -> io::Result<()> {
        let text = self
            .live
            .get_mut(&lease.id)
            .ok_or(ErrorKind::InvalidData)?
            .publish
            .text
            .outgoing(self.gateway.sdk.now_ns());
        let r = tokio::time::timeout(
            Duration::from_secs(2),
            self.send(
                Operation::Inspect {
                    attachment: lease.id,
                    text,
                },
                None,
            ),
        )
        .await??
        .ok_or(ErrorKind::InvalidData)?;
        if r.generation != generation {
            return Err(ErrorKind::InvalidData.into());
        }
        let live = self.live.get_mut(&lease.id).ok_or(ErrorKind::InvalidData)?;
        if let Some(snapshot) = r.native {
            let raw = peer_snapshot(
                snapshot,
                u32::from(lease.key.proxy_credential_version.is_some()),
            )?;
            live.publish.publish(raw);
        }
        if let Some(message) = r.text {
            live.publish.text.incoming(
                message,
                self.gateway.sdk.now_ns(),
                live.window.expires(),
            )?;
        }
        lease
            .connection(r.connected)
            .map_err(|_| ErrorKind::InvalidData)?;
        if let Some((finish, played)) = lease
            .observe(r.finish)
            .map_err(|_| ErrorKind::InvalidData)?
        {
            self.send(Operation::Complete { finish, played }, None)
                .await?;
            lease.confirm(finish);
        }
        self.renew(lease.id).await
    }
    async fn observe(&mut self, closing: &Arc<AtomicBool>) -> io::Result<()> {
        self.reconnect().await?;
        let mut snapshot = BTreeMap::new();
        let rows: Vec<_> = self.active.values().cloned().collect();
        for row in rows {
            let key = row.key;
            let transport = u32::from(key.proxy_credential_version.is_some());
            let r = tokio::time::timeout(
                Duration::from_secs(2),
                self.send(Operation::Observe(key), None),
            )
            .await??
            .ok_or(ErrorKind::InvalidData)?;
            let peers: Vec<_> = self
                .live
                .values()
                .filter(|l| l.lease.key == key)
                .map(|l| l.lease.clone())
                .collect();
            for lease in peers {
                if r.generation
                    != self
                        .visible
                        .lock()
                        .unwrap()
                        .get(&key.port)
                        .ok_or(ErrorKind::InvalidData)?
                        .1
                        .generation
                {
                    return Err(ErrorKind::InvalidData.into());
                }
                if let Err(error) = self.inspect(&lease, r.generation).await {
                    if error.kind() != ErrorKind::PermissionDenied {
                        return Err(error);
                    }
                    lease.revoke();
                }
            }
            let observation = if let Some(data) = r.native {
                let raw: echo::AccountObservation = serde_json::from_value(data)?;
                if raw.abi_version != 1
                    || raw.struct_size as usize != size_of_val(&raw)
                    || raw.transport != transport
                    || raw.generation != r.generation
                    || raw.node_number != row.settings.node_number
                    || raw.state != r.state
                    || raw.fresh != u32::from(r.fresh)
                    || raw.registered != u32::from(r.registered)
                    || raw.available != u32::from(r.available)
                {
                    return Err(ErrorKind::InvalidData.into());
                }
                raw
            } else {
                echo::AccountObservation {
                    struct_size: size_of::<echo::AccountObservation>() as u32,
                    abi_version: 1,
                    node_number: row.settings.node_number,
                    state: r.state,
                    generation: r.generation,
                    transport,
                    registered: u32::from(r.registered),
                    fresh: u32::from(r.fresh),
                    available: u32::from(r.available),
                    registration_age_ms: u64::MAX,
                    snapshot_age_ms: u64::MAX,
                    retry_in_ms: u64::MAX,
                    ..Default::default()
                }
            };
            snapshot.insert(
                key.port,
                (
                    key,
                    observation,
                    self.session.as_ref().ok_or(ErrorKind::NotConnected)?.worker,
                ),
            );
        }
        *self.visible.lock().unwrap() = snapshot;
        self.listen(closing).await
    }
    pub(super) async fn run(
        mut self,
        rx: mpsc::Receiver<Phase>,
        calls: mpsc::Receiver<Dial>,
        closing: Arc<AtomicBool>,
    ) {
        let mut due = tokio::time::Instant::now();
        while !closing.load(Ordering::Acquire) {
            let retired: Vec<_> = self
                .live
                .values()
                .filter(|l| l.lease.closed.load(Ordering::Acquire))
                .map(|l| l.lease.id)
                .collect();
            for id in retired {
                // Media has already been revoked. Do not wait for an
                // unresponsive control owner before accepting a fresh one.
                let live = self.live.remove(&id).unwrap();
                let release = tokio::time::timeout(
                    Duration::from_millis(250),
                    self.send(Operation::Release(id), None),
                );
                if let Ok(Ok(Some(report))) = release.await {
                    if let Some(raw) = terminal_snapshot(
                        report,
                        live.generation,
                        u32::from(live.lease.key.proxy_credential_version.is_some()),
                    ) {
                        let _ = live.lease.terminal.set(raw);
                    }
                }
                if self.session.is_none() {
                    self.retire();
                    break;
                }
            }
            match rx.try_recv() {
                Ok(Phase {
                    attempt,
                    number,
                    writes,
                    ack,
                }) => {
                    let result = self.transition(attempt, number, writes).await;
                    if self.session.is_none() {
                        self.retire();
                    }
                    let _ = ack.send(result.is_ok());
                    due = tokio::time::Instant::now();
                }
                Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {
                    if let Ok(attempt) = calls.try_recv() {
                        if self.dial(attempt).await.is_err() {
                            self.retire();
                        }
                    }
                    if !self.active.is_empty()
                        && self.next.is_none()
                        && due <= tokio::time::Instant::now()
                    {
                        let had_session = self.session.is_some();
                        let delay = if self.observe(&closing).await.is_err() {
                            self.retire();
                            retry_delay(had_session)
                        } else {
                            Duration::from_millis(100)
                        };
                        due = tokio::time::Instant::now() + delay;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
        if let Some(session) = self.session.take() {
            let _ = session.withdraw().await;
        }
        self.retire();
    }
}

#[cfg(test)]
#[path = "owner_tests.rs"]
mod tests;

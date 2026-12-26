//! Station client for one account and its dialogs. One ticket at a time retains the exact
//! connection until its authenticated terminal receipt. No audio callback enters here.
mod dispatch;
use super::{
    DialReply, Error, Incoming, Observed, PreparedAccount, PrivateCall, Protocol, Request,
};
use crate::gateway_pcm::{Audio, Grant, Worker, now_ns};
use crate::{calls::Admission, progress::Progress};
use base64::{Engine, engine::general_purpose::STANDARD};
use rptadv_station_ipc::Channel;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, ErrorKind, Write},
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    },
    time::{Duration, Instant},
};
use tokio::{net::UnixStream, runtime::Builder, time::timeout};
use uuid::Uuid;
use zeroize::Zeroizing;

const LIMIT: u32 = 8192;
const POLL: Duration = Duration::from_millis(10);
const EXCHANGE: Duration = Duration::from_secs(2);
const TRANSFER: Duration = Duration::from_secs(73);

// Match the station-owned originate window without depending on Product.
const SIP_DIAL_WINDOW: Duration = Duration::from_secs(35);

/// SIP retains the station origination window; IAX keeps its separate bound.
fn dial_window(protocol: Protocol) -> Duration {
    match protocol {
        Protocol::Sip => SIP_DIAL_WINDOW,
        Protocol::Iax2 => Duration::from_secs(13),
    }
}

async fn stopped(stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        tokio::time::sleep(POLL).await;
    }
}

#[derive(Clone)]
pub(super) enum Trial {
    Registration,
    Bidirectional(Incoming),
    Outbound(Protocol),
    ConcurrentSip,
    Incoming(Protocol, Incoming),
    IncomingSipPair(Incoming),
}
impl Trial {
    fn incoming(&self) -> Option<(&Incoming, usize)> {
        match self {
            Self::Incoming(_, callback) => Some((callback, 1)),
            Self::Bidirectional(callback) => Some((callback, 8)),
            Self::IncomingSipPair(callback) => Some((callback, 2)),
            _ => None,
        }
    }

    pub(super) fn outbound(&self) -> Option<Protocol> {
        match self {
            Self::Outbound(protocol) => Some(*protocol),
            Self::ConcurrentSip => Some(Protocol::Sip),
            _ => None,
        }
    }
    pub(super) fn can_dial(&self, protocol: Protocol) -> bool {
        matches!(self, Self::Bidirectional(_)) || self.outbound() == Some(protocol)
    }

    pub(super) fn concurrent_dials(&self) -> bool {
        matches!(self, Self::ConcurrentSip | Self::Bidirectional(_))
    }

    pub(super) fn accepts(&self, protocol: Protocol) -> bool {
        match self {
            Self::Registration | Self::Bidirectional(_) => true,
            Self::IncomingSipPair(_) | Self::ConcurrentSip => protocol == Protocol::Sip,
            Self::Outbound(selected) | Self::Incoming(selected, _) => protocol == *selected,
        }
    }
    fn operation(&self) -> &'static str {
        match self {
            Self::Registration => "register",
            Self::Bidirectional(_) => "register_bidirectional",
            Self::Outbound(Protocol::Sip) => "register_outbound_sip",
            Self::ConcurrentSip => "register_outbound_sip_concurrent",
            Self::Outbound(Protocol::Iax2) => "register_outbound_iax2",
            Self::Incoming(Protocol::Sip, _) => "register_incoming_sip",
            Self::IncomingSipPair(_) => "register_incoming_sip_pair",
            Self::Incoming(Protocol::Iax2, _) => "register_incoming_iax2",
        }
    }
}

#[derive(Clone)]
pub(super) struct Endpoint {
    lease: Arc<std::sync::Mutex<Uuid>>,
    leases: Arc<std::sync::Mutex<BTreeMap<String, Uuid>>>,
    station: Uuid,
    path: PathBuf,
    uid: u32,
    pid: i32,
    pub(super) trial: Trial,
}

enum RegistrationReceipt {
    Registered,
    Rejected,
}

struct Session {
    channel: Channel<LIMIT>,
    listener: (u64, u64),
    lease: Uuid,
    grant: Value,
    row: Arc<PreparedAccount>,
    sequence: u64,
    media: tokio::task::JoinSet<io::Result<()>>,
    pending: VecDeque<Attempt>,
}

struct Dial {
    progress: Arc<Progress>,
    cancel: Arc<AtomicBool>,
    result: SyncSender<DialReply>,
}

impl Dial {
    fn complete(self, call: Option<PrivateCall>) {
        let _ = self
            .result
            .send(DialReply::Final(call.ok_or(Error::Retired)));
    }
}

struct Attempt {
    target: Dial,
    endpoint: Grant,
    expected: Value,
    until: tokio::time::Instant,
    early: tokio::task::JoinSet<io::Result<()>>,
    rang: bool,
}

impl Endpoint {
    /// Accept=yes leaves the listening socket with the system manager. SocketUser
    /// controls who can connect, not the peer credentials seen by the client.
    pub(super) fn systemd() -> Self {
        Self {
            lease: Arc::default(),
            leases: Arc::default(),
            station: Uuid::new_v4(),
            path: "/run/rpt-advanced-phone-gateway.sock".into(),
            uid: 0,
            pid: 1,
            trial: Trial::Registration,
        }
    }

    pub(super) fn lease(&self) -> Result<Uuid, Error> {
        self.lease.lock().map(|id| *id).map_err(|_| Error::Provider)
    }

    pub(super) fn lease_for(&self, account: &str) -> Result<Uuid, Error> {
        if matches!(self.trial, Trial::Bidirectional(_)) {
            return self
                .leases
                .lock()
                .map_err(|_| Error::Provider)?
                .get(account)
                .copied()
                .ok_or(Error::Retired);
        }
        self.lease()
    }

    fn publish(&self, observed: &Observed, active: Option<&Session>) -> Result<(), Error> {
        let mut table = observed.lock().map_err(|_| Error::Provider)?;
        table.clear();
        *self.lease.lock().map_err(|_| Error::Provider)? = active.map_or(Uuid::nil(), |s| s.lease);
        if let Some(session) = active {
            table.insert(
                session.row.account_id().to_string(),
                (session.row.generation(), 2),
            );
        }
        Ok(())
    }

    pub(super) fn serve(
        self,
        receiver: Receiver<Request>,
        stop: Arc<AtomicBool>,
        observed: Observed,
    ) -> Result<(), Error> {
        if matches!(self.trial, Trial::Bidirectional(_)) {
            return dispatch::run(self, receiver, stop, observed);
        }
        self.serve_account(receiver, stop, observed)
    }

    fn serve_account(
        self,
        receiver: Receiver<Request>,
        stop: Arc<AtomicBool>,
        observed: Observed,
    ) -> Result<(), Error> {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| Error::Provider)?;
        let outcome = runtime.block_on(self.run(receiver, stop, &observed));
        self.publish(&observed, None)?;
        outcome
    }

    async fn run(
        &self,
        receiver: Receiver<Request>,
        stop: Arc<AtomicBool>,
        observed: &Observed,
    ) -> Result<(), Error> {
        let station = self.station;
        let mut live: Option<Session> = None;
        let mut renewed = Instant::now();
        while !stop.load(Ordering::Acquire) {
            // Active PCM tasks share the runtime. Never park it on a mailbox wait.
            let wait = if live
                .as_ref()
                .is_some_and(|s| !s.media.is_empty() || !s.pending.is_empty())
            {
                Duration::ZERO
            } else {
                POLL
            };
            let mut lost = false;
            match receiver.recv_timeout(wait) {
                Ok(Request::Select { rows, result, .. }) => {
                    let next = rows.into_values().next();
                    let same = live
                        .as_ref()
                        .zip(next.as_ref())
                        .is_some_and(|(old, new)| Arc::ptr_eq(&old.row, new));
                    if !same {
                        self.publish(observed, None)?;
                    }
                    // Bound the entire transfer below the frontend's existing ticket deadline.
                    let outcome =
                        timeout(TRANSFER, self.apply(station, &mut live, next, same)).await;
                    let applied = matches!(outcome, Ok(Ok(())));
                    let rejected_policy = matches!(outcome, Ok(Err(ref error)) if error.kind() == ErrorKind::InvalidInput);
                    self.publish(observed, live.as_ref().filter(|_| applied))?;
                    let _ = result.send(if applied {
                        Ok(())
                    } else {
                        Err(Error::Provider)
                    });
                    // A lost receipt after sending credentials cannot authorize rollback
                    // or a second registration. A failed initial handshake had no effect.
                    if !applied && !rejected_policy && live.is_some() {
                        return Err(Error::Provider);
                    }
                    renewed = Instant::now();
                }
                Ok(Request::Dial {
                    lease,
                    port,
                    account,
                    generation,
                    destination,
                    progress,
                    cancel,
                    result,
                    ..
                }) => {
                    let Some(session) = live.as_mut().filter(|s| {
                        self.trial.can_dial(s.row.protocol())
                            && s.lease == lease
                            && s.row.generation() == generation
                            && s.row.port_id().to_string() == port
                            && s.row.account_id().to_string() == account
                            && !cancel.load(Ordering::Acquire)
                    }) else {
                        let _ = result.send(DialReply::Final(Err(Error::Retired)));
                        continue;
                    };
                    self.require_listener(session)
                        .map_err(|_| Error::Provider)?;
                    // An interrupted or ambiguous originate is never replayed.
                    let target = Dial {
                        progress,
                        cancel,
                        result: result.clone(),
                    };
                    let wait = dial_window(session.row.protocol());
                    let call = tokio::select! {
                        biased;
                        ()=stopped(&stop)=>return Err(Error::Retired),
                        response=timeout(wait,session.dial(destination,target,self.trial.concurrent_dials()))=>response.unwrap_or_else(|e|Err(e.into())),
                    };
                    match call {
                        Ok(()) => {}
                        Err(error) if interrupted(&error) => {
                            lost = true;
                            let _ = result.send(DialReply::Final(Err(Error::Retired)));
                        }
                        Err(_) => return Err(Error::Provider),
                    };
                    renewed = Instant::now();
                }
                Err(RecvTimeoutError::Timeout) => {}
                _ => break,
            }
            if let Some(session) = &mut live {
                if !lost && !session.pending.is_empty() {
                    self.require_listener(session)
                        .map_err(|_| Error::Provider)?;
                    let turn = tokio::select! {
                        biased;
                        ()=stopped(&stop)=>return Err(Error::Retired),
                        reply=timeout(EXCHANGE,session.advance())=>reply.unwrap_or_else(|e|Err(e.into())),
                    };
                    lost = match turn {
                        Ok(()) => false,
                        Err(error) if interrupted(&error) => true,
                        Err(_) => return Err(Error::Provider),
                    };
                    renewed = Instant::now();
                }
                let incoming = self.trial.incoming();
                let interval = if incoming.is_some() {
                    Duration::from_millis(50)
                } else {
                    Duration::from_secs(5)
                };
                if !lost && renewed.elapsed() >= interval {
                    self.require_listener(session)
                        .map_err(|_| Error::Provider)?;
                    let observation = match incoming {
                        Some((callback, limit)) => tokio::select! {
                            biased;
                            ()=stopped(&stop)=>return Err(Error::Retired),
                            result=timeout(2*EXCHANGE, session.poll(callback, limit))=>result.unwrap_or_else(|e|Err(e.into())),
                        },
                        None => session.observe().await,
                    };
                    lost = match observation {
                        Ok(()) => false,
                        Err(error) if interrupted(&error) => true,
                        Err(_) => return Err(Error::Provider),
                    };
                    renewed = Instant::now();
                } else if !lost {
                    let delay = if session.pending.is_empty() {
                        POLL
                    } else {
                        Duration::from_millis(1)
                    };
                    lost = timeout(delay, session.channel.interrupted()).await.is_ok();
                }
                if lost {
                    self.publish(observed, None)?;
                    let previous = live.take().expect("confirmed registration");
                    let replacement = self
                        .recover(station, previous, &stop, &receiver)
                        .await
                        .map_err(|_| Error::Provider)?;
                    self.publish(observed, Some(&replacement))?;
                    live = Some(replacement);
                    renewed = Instant::now();
                }
            }
        }
        Ok(())
    }

    fn listener(&self) -> io::Result<(u64, u64)> {
        let stat = std::fs::symlink_metadata(&self.path)?;
        Ok((stat.dev(), stat.ino()))
    }

    fn require_listener(&self, session: &Session) -> io::Result<()> {
        if self.listener()? != session.listener {
            return Err(ErrorKind::NotConnected.into());
        }
        Ok(())
    }

    /// Only a confirmed registration survives transport loss. Abort before
    /// resending credentials if the station, account or socket was retired.
    async fn recover(
        &self,
        station: Uuid,
        mut old: Session,
        stop: &AtomicBool,
        requests: &Receiver<Request>,
    ) -> io::Result<Session> {
        drop(old.channel);
        old.pending.clear();
        old.media.shutdown().await;
        // A queued selection supersedes the old authority. Dropping its
        // receipt fails closed: a lost withdrawal was never acknowledged.
        let check = || {
            if stop.load(Ordering::Acquire)
                || !matches!(
                    requests.try_recv(),
                    Err(TryRecvError::Empty) | Ok(Request::Dial { .. })
                )
                || self.listener()? != old.listener
            {
                return Err(io::Error::from(ErrorKind::NotConnected));
            }
            Ok(())
        };
        let reconnect = async {
            // Stay below the socket's activation burst, even if a hung
            // worker occupies its one slot through watchdog expiry.
            for delay in [250, 2000, 6000, 15000] {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                check()?;
                let handshake = timeout(EXCHANGE, self.connect(station, Arc::clone(&old.row)))
                    .await
                    .unwrap_or_else(|e| Err(e.into()));
                let mut next = match handshake {
                    Ok(next) => next,
                    Err(error) if interrupted(&error) => continue,
                    Err(error) => return Err(error),
                };
                if old.grant["worker"] == next.grant["worker"] {
                    return Err(ErrorKind::InvalidData.into());
                }
                check()?;
                // Only an authenticated busy receipt proves a live lock prevented
                // activation. No ambiguous post-grant result is retried.
                match timeout(TRANSFER, next.register(&self.trial)).await? {
                    Err(error) if error.kind() == ErrorKind::WouldBlock => continue,
                    Err(error) => return Err(error),
                    Ok(RegistrationReceipt::Rejected) => return Err(ErrorKind::InvalidData.into()),
                    Ok(RegistrationReceipt::Registered) => {}
                }
                check()?;
                return Ok(next);
            }
            Err(ErrorKind::TimedOut.into())
        };
        tokio::select! {
            biased;
            ()=async{while check().is_ok(){tokio::time::sleep(POLL).await}}=>Err(ErrorKind::Interrupted.into()),
            result=reconnect=>result,
        }
    }

    async fn apply(
        &self,
        station: Uuid,
        live: &mut Option<Session>,
        next: Option<Arc<PreparedAccount>>,
        same: bool,
    ) -> io::Result<()> {
        let replacing = live.is_some();
        if let Some(session) = live.as_mut() {
            if same {
                self.require_listener(session)?;
                return session.observe().await;
            }
            if let Some(candidate) = next.as_ref()
                && matches!(self.trial, Trial::Bidirectional(_))
                && session.row.same_registration(candidate)
            {
                self.require_listener(session)?;
                session.policy(candidate.jitter_ms()).await?;
                session.row = Arc::clone(candidate);
                return Ok(());
            }
            session.pending.clear();
            session.media.shutdown().await;
            session.command("withdraw", "withdrawn").await?;
            *live = None;
        }
        if let Some(row) = next {
            // Only the pre-grant handshake can be retried. After a confirmed
            // withdrawal the previous service can briefly occupy MaxConnections.
            let session = timeout(EXCHANGE, async {
                match self.connect(station, Arc::clone(&row)).await {
                    Err(error)
                        if replacing
                            && matches!(
                                error.kind(),
                                ErrorKind::BrokenPipe
                                    | ErrorKind::ConnectionReset
                                    | ErrorKind::UnexpectedEof
                            ) =>
                    {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        self.connect(station, row).await
                    }
                    result => result,
                }
            })
            .await??;
            let receipt = live.insert(session).register(&self.trial).await?;
            if let RegistrationReceipt::Rejected = receipt {
                // The worker confirmed its own empty selection and retirement.
                // Keep this account owner available for Product's explicit reversal.
                *live = None;
                return Err(ErrorKind::PermissionDenied.into());
            }
        }
        Ok(())
    }

    async fn connect(&self, station: Uuid, row: Arc<PreparedAccount>) -> io::Result<Session> {
        let listener = self.listener()?;
        let stream = UnixStream::connect(&self.path).await?;
        let mut channel = Channel::connect(stream, self.uid, Some(self.pid)).await?;
        let hello = channel.receive().await?;
        let worker = hello["worker"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(ErrorKind::InvalidData)?;
        if worker.is_nil() || hello != json!({"worker":worker.to_string()}) {
            return Err(ErrorKind::InvalidData.into());
        }
        let lease = Uuid::new_v4();
        let grant = json!({
            "worker":worker.to_string(),"station":station.to_string(),"request_id":lease.to_string(),
            "port_id":row.port_id().to_string(),"account_id":row.account_id().to_string(),"generation":row.generation(),
        });
        Ok(Session {
            channel,
            listener,
            lease,
            grant,
            row,
            sequence: 0,
            media: tokio::task::JoinSet::new(),
            pending: VecDeque::new(),
        })
    }
}

fn interrupted(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::BrokenPipe
            | ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionReset
            | ErrorKind::TimedOut
    )
}

/// Encode directly into the caller's bounded private frame. Keep credentials
/// out of serde values and reserve the closing quote and braces before encoding.
fn registration_frame(
    row: &PreparedAccount,
    grant: &Value,
    trial: &Trial,
    frame: &mut [u8],
) -> io::Result<usize> {
    let op = trial.operation();
    let (server, port) = row.endpoint();
    let protocol = match row.protocol() {
        Protocol::Sip => "sip",
        Protocol::Iax2 => "iax2",
    };
    let mut writer = io::Cursor::new(&mut *frame);
    write!(
        writer,
        r#"{{"op":"{op}","grant":{grant},"account":{{"protocol":"{protocol}","server":{},"port":{port},"username":{},"jitter_ms":{},"credential_b64":""#,
        json!(server),
        json!(row.username()),
        json!(row.jitter_ms())
    )?;
    let start = writer.position() as usize;
    let limit = frame.len().saturating_sub(3);
    let target = frame.get_mut(start..limit).ok_or(ErrorKind::InvalidInput)?;
    let count = STANDARD
        .encode_slice(row.credential().as_bytes(), target)
        .map_err(|_| ErrorKind::InvalidInput)?;
    let end = start + count;
    frame[end..end + 3].copy_from_slice(br#""}}"#);
    Ok(end + 3)
}

impl Session {
    fn next_endpoint(&mut self) -> io::Result<Grant> {
        self.sequence = self.sequence.checked_add(1).ok_or(ErrorKind::InvalidData)?;
        let id = |name: &str| {
            self.grant[name]
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or(ErrorKind::InvalidData)
        };
        Ok(Grant {
            station: id("station")?,
            worker: id("worker")?,
            endpoint: Uuid::new_v4(),
            generation: self.sequence,
            rate: 8000,
            downlink: 0,
            uplink: 0,
            expires: now_ns() + 600_000_000_000,
        })
    }

    /// The worker never initiates a control exchange. Even a negative reply
    /// consumes this endpoint and sequence. Hold both pumps until admission.
    async fn poll(&mut self, incoming: &Incoming, limit: usize) -> io::Result<()> {
        self.media.try_join_next();
        let grant = self.next_endpoint()?;
        let endpoint = grant.endpoint.to_string();
        self.channel
            .send(&json!({"grant":self.grant,"op":{"poll":{
                "sequence":self.sequence,"endpoint":endpoint,"expires":grant.expires,
            }}}))
            .await?;
        let mut expected =
            json!({"grant":self.grant,"sequence":self.sequence,"endpoint":endpoint,"state":"idle"});
        let offer = self.channel.receive().await?;
        if offer == expected {
            return Ok(());
        }
        let (source, digits) = self.dialog(&mut expected, &offer, "offered")?;
        let (mut worker, audio) = self.attach(grant, expected.clone()).await?;
        let approval = Arc::new(Admission::default());
        let decision = Arc::downgrade(&approval);
        let call = self.prepare(&mut worker, audio, source, digits, Some(approval))?;
        if self.media.len() < limit {
            incoming(call);
        }
        let accepted = decision.upgrade().is_some_and(|a| a.requested());
        self.channel
            .send(&json!({"grant":self.grant,"op":{"decision":{
                "sequence":self.sequence,"endpoint":endpoint,"call":offer["call"],"accept":accepted,
            }}}))
            .await?;
        let result = self.channel.receive().await?;
        expected["state"] = json!("declined");
        if result == expected {
            return Ok(());
        }
        expected["state"] = json!("answered");
        if !accepted || result != expected {
            return Err(ErrorKind::InvalidData.into());
        }
        if let Some(admission) = decision.upgrade() {
            self.media.spawn(worker.run());
            admission.confirm();
        }
        Ok(())
    }

    async fn dial(
        &mut self,
        destination: String,
        target: Dial,
        concurrent: bool,
    ) -> io::Result<()> {
        self.media.try_join_next();
        let available = if concurrent {
            self.pending.try_reserve(1).is_ok()
        } else {
            self.media.is_empty()
        };
        if !available {
            target.complete(None);
            return Ok(());
        }
        let grant = self.next_endpoint()?;
        let endpoint = grant.endpoint;
        let monitor = Uuid::new_v4();
        self.channel.send(&json!({"grant":self.grant,"op":{"dial":{
            "sequence":self.sequence,"endpoint":endpoint.to_string(),"progress":monitor.to_string(),"expires":grant.expires,"destination":destination,
        }}})).await?;
        let expected = json!({"grant":self.grant,"sequence":self.sequence,"endpoint":endpoint.to_string(),"state":"refused"});
        let early = Grant {
            endpoint: monitor,
            ..grant.clone()
        };
        let Some((owner, mut queue)) = self.provisional(&expected, early).await? else {
            target.progress.observe(false, true, 0);
            target.complete(None);
            return Ok(());
        };
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(owner.run());
        if concurrent {
            // Keep the progress stream on its own timer even while another
            // attempt is transferring a descriptor or awaiting a response.
            let progress = Arc::clone(&target.progress);
            let cancel = Arc::clone(&target.cancel);
            tasks.spawn(async move {
                while !cancel.load(Ordering::Acquire) {
                    Self::forward(&mut queue, &progress)?;
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                Ok(())
            });
            self.pending.push_back(Attempt {
                target,
                endpoint: grant,
                expected,
                early: tasks,
                rang: false,
                until: tokio::time::Instant::now() + dial_window(self.row.protocol()),
            });
            return Ok(());
        }
        let receipt = self
            .await_answer(&expected, queue, tasks, &target.progress, &target.cancel)
            .await?;
        let answer = self
            .answer(grant, expected, receipt, &target.progress)
            .await?;
        target.complete(answer);
        Ok(())
    }

    /// One control exchange per turn keeps every other pending dial eligible.
    /// The original control receipt is the only way to adopt an answered peer.
    async fn advance(&mut self) -> io::Result<()> {
        let mut attempt = self.pending.pop_front().expect("pending dial");
        let cancel = attempt.target.cancel.load(Ordering::Acquire);
        self.channel.send(&json!({"grant":self.grant,"op":{"advance":{
            "sequence":attempt.endpoint.generation,"endpoint":attempt.endpoint.endpoint.to_string(),"cancel":cancel,
        }}})).await?;
        let receipt = tokio::time::timeout_at(attempt.until, self.channel.receive()).await??;
        if !cancel && matches!(receipt["state"].as_str(), Some("pending" | "ringing")) {
            let mut expected = attempt.expected.clone();
            expected["state"] = receipt["state"].clone();
            if receipt != expected {
                return Err(ErrorKind::InvalidData.into());
            }
            if receipt["state"] == "ringing" {
                if attempt.rang {
                    return Err(ErrorKind::InvalidData.into());
                }
                attempt.rang = true;
                attempt.target.progress.observe(true, false, 0);
            }
            self.pending.push_back(attempt);
            return Ok(());
        }
        if cancel && receipt != attempt.expected {
            return Err(ErrorKind::InvalidData.into());
        }
        attempt.early.shutdown().await;
        let answer = self
            .answer(
                attempt.endpoint,
                attempt.expected,
                receipt,
                &attempt.target.progress,
            )
            .await?;
        attempt.target.complete(answer);
        Ok(())
    }

    async fn answer(
        &mut self,
        grant: Grant,
        mut expected: Value,
        receipt: Value,
        progress: &Progress,
    ) -> io::Result<Option<PrivateCall>> {
        if let Some(status) = receipt["status"]
            .as_u64()
            .filter(|n| (300..=699).contains(n))
        {
            expected["status"] = json!(status);
        }
        if receipt == expected {
            progress.observe(false, true, receipt["status"].as_u64().unwrap_or(0) as u32);
            return Ok(None);
        }
        if receipt.get("status").is_some() {
            return Err(ErrorKind::InvalidData.into());
        }
        let (source, digits) = self.dialog(&mut expected, &receipt, "answered")?;
        progress.observe(false, true, 200);
        let (mut worker, audio) = self.attach(grant, expected).await?;
        let call = self.prepare(&mut worker, audio, source, digits, None)?;
        self.media.spawn(worker.run());
        Ok(Some(call))
    }

    fn dialog(
        &self,
        expected: &mut Value,
        receipt: &Value,
        state: &str,
    ) -> io::Result<(std::net::SocketAddr, u32)> {
        let call = receipt["call"]
            .as_u64()
            .filter(|n| *n != 0)
            .ok_or(ErrorKind::InvalidData)?;
        let source: std::net::SocketAddr = receipt["source"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or(ErrorKind::InvalidData)?;
        expected["state"] = json!(state);
        expected["call"] = json!(call);
        expected["source"] = json!(source);
        let digits = receipt["digits"]
            .as_u64()
            .filter(|v| match self.row.protocol() {
                Protocol::Sip => matches!(v, 0 | 64 | 512),
                Protocol::Iax2 => *v == 0,
            })
            .ok_or(ErrorKind::InvalidData)?;
        expected["digits"] = json!(digits);
        if receipt != expected {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok((source, digits as u32))
    }

    fn prepare(
        &self,
        worker: &mut Worker,
        audio: Audio,
        source: std::net::SocketAddr,
        digits: u32,
        admission: Option<Arc<Admission>>,
    ) -> io::Result<PrivateCall> {
        // The confirmed native call number only identifies a dialog within
        // this worker. Product may still hold that dialog across restart.
        static NEXT_CALL: AtomicU64 = AtomicU64::new(1);
        let station_call = NEXT_CALL
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| ErrorKind::InvalidData)?;
        PrivateCall::gateway(
            &self.row,
            station_call,
            source,
            audio,
            worker,
            digits,
            admission,
        )
    }

    /// A distinct, receive-only attachment carries provisional samples. No
    /// provisional queue survives refusal, cancellation or the final answer.
    async fn provisional(
        &mut self,
        base: &Value,
        monitor: Grant,
    ) -> io::Result<Option<(Worker, Audio)>> {
        let mut state = base.clone();
        state["state"] = json!("provisional");
        state["endpoint"] = json!(monitor.endpoint.to_string());
        let receipt = timeout(EXCHANGE, self.channel.receive()).await??;
        if receipt == *base {
            return Ok(None);
        }
        if receipt != state {
            return Err(ErrorKind::InvalidData.into());
        }
        self.attach(monitor, state).await.map(Some)
    }

    fn forward(queue: &mut Audio, progress: &Progress) -> io::Result<()> {
        let now = now_ns();
        while let Some(block) = queue
            .receive(now)
            .inspect_err(|_| progress.gateway_read_error())?
        {
            progress.forwarded(now, &block);
        }
        Ok(())
    }

    async fn await_answer(
        &mut self,
        base: &Value,
        mut queue: Audio,
        mut tasks: tokio::task::JoinSet<io::Result<()>>,
        progress: &Progress,
        cancel: &AtomicBool,
    ) -> io::Result<Value> {
        // The sender can retire the early socket before its terminal receipt.
        // Keep a single read alive, including across partial control frames.
        let reply = async {
            let mut state = base.clone();
            state["state"] = json!("ringing");
            let frame = self.channel.receive().await?;
            if frame != state {
                return Ok(frame);
            }
            progress.observe(true, false, 0);
            self.channel.receive().await
        };
        tokio::pin!(reply);
        loop {
            tokio::select! {
                answer=&mut reply=>return answer,
                ()=tokio::time::sleep(Duration::from_millis(2))=>{
                if cancel.load(Ordering::Acquire){
                    tasks.abort_all();
                    return timeout(EXCHANGE,&mut reply).await?;
                }
                Self::forward(&mut queue,progress)?;
                }
            }
        }
    }

    async fn attach(&mut self, grant: Grant, mut expected: Value) -> io::Result<(Worker, Audio)> {
        let offer = grant.offer(self.channel.as_ref())?;
        expected["state"] = json!("attached");
        if timeout(EXCHANGE, self.channel.receive()).await?? != expected {
            return Err(ErrorKind::InvalidData.into());
        }
        offer.confirm()
    }
    async fn register(&mut self, trial: &Trial) -> io::Result<RegistrationReceipt> {
        {
            let mut frame = Zeroizing::new([0; LIMIT as usize]);
            let size = registration_frame(&self.row, &self.grant, trial, &mut frame[..])?;
            self.channel.send_bytes(&frame[..size]).await?;
        }
        let response = self.channel.receive().await?;
        if response == json!({"grant":self.grant,"state":"registered"}) {
            Ok(RegistrationReceipt::Registered)
        } else if matches!(trial, Trial::Bidirectional(_))
            && self.row.protocol() == Protocol::Sip
            && response == json!({"grant":self.grant,"state":"registration_rejected"})
        {
            Ok(RegistrationReceipt::Rejected)
        } else if matches!(trial, Trial::Bidirectional(_))
            && response == json!({"grant":self.grant,"state":"busy"})
        {
            Err(ErrorKind::WouldBlock.into())
        } else {
            Err(ErrorKind::InvalidData.into())
        }
    }

    async fn policy(&mut self, jitter_ms: [u32; 3]) -> io::Result<()> {
        self.channel
            .send(&json!({"grant":self.grant,"op":{"policy":{"jitter_ms":jitter_ms}}}))
            .await?;
        let response = self.channel.receive().await?;
        if response == json!({"grant":self.grant,"state":"policy_applied"}) {
            Ok(())
        } else if response == json!({"grant":self.grant,"state":"policy_rejected"}) {
            Err(ErrorKind::InvalidInput.into())
        } else {
            Err(ErrorKind::InvalidData.into())
        }
    }

    async fn observe(&mut self) -> io::Result<()> {
        timeout(EXCHANGE, self.command("observe", "registered")).await?
    }
    async fn command(&mut self, op: &str, state: &str) -> io::Result<()> {
        self.channel
            .send(&json!({"op":op,"grant":self.grant}))
            .await?;
        self.confirm(state).await
    }
    async fn confirm(&mut self, state: &str) -> io::Result<()> {
        if self.channel.receive().await? != json!({"grant":self.grant,"state":state}) {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

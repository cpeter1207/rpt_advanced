//! Opt-in standalone control for one listener. Neither the default host nor
//! Asterisk selects this transport. Use only from a non-audio Tokio owner.
//! Each effect consumes its handle. A failed or cancelled exchange drops
//! the stream and cannot implicitly retry or fall back to a local listener.
use super::{managed::Authority, playout};
use crate::registration::RegistrarState;
use base64::{Engine, engine::general_purpose::STANDARD};
use rptadv_peer_support::sealed_records::SecretBytes;
use rptadv_station_ipc::Channel;
use serde_json::{Value, json};
use std::{
    io::{self, ErrorKind, Write},
    path::PathBuf,
    time::Duration,
};
use tokio::{net::UnixStream, time::timeout};
use uuid::Uuid;
use zeroize::Zeroizing;

mod group;
pub use group::{ListenerAccount, Selection};
mod listener;
pub use listener::Listener;
mod outbound;
pub(crate) use outbound::Outbound;

#[cfg(test)]
mod tests;

const LIMIT: u32 = 8192;
const EXCHANGE: Duration = Duration::from_secs(2);
// The worker allows sixteen seconds for a bounded HTTPS exchange and DNS drain.
const RETIRE: Duration = Duration::from_secs(18);

/// HTTPS settings borrowed from one selected, authenticated account.
#[derive(Clone, Copy)]
pub struct Registration<'a> {
    /// The configured registrar endpoint.
    pub endpoint: &'a str,
    /// Configured refresh period in seconds.
    pub interval_s: u16,
    /// Exact encrypted-record version used to resolve this credential.
    pub record_version: [u8; 16],
    /// Opaque password for this registrar only.
    pub credential: &'a SecretBytes,
}

/// An idle station incarnation. Recover this owner only on confirmed withdrawal.
pub struct Gateway {
    path: PathBuf,
    uid: u32,
    pid: i32,
    station: Uuid,
    dial_only: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Preparation {
    Account,
    Dial,
    Registration,
}

/// Reversible selection. Neither the socket nor registrar is active yet.
pub struct Prepared(Session);

/// Acknowledged listener, including its most recent distinct registrar state.
pub struct Active {
    session: Session,
    registration: Option<RegistrarState>,
}

struct Session {
    owner: Gateway,
    account: Option<Authority>,
    table: Option<group::Table>,
    channel: Channel<LIMIT>,
    grant: Value,
    registering: bool,
    worker: Uuid,
    sequence: u64,
    shared: bool,
    attached: Option<(Uuid, u64)>,
    events: Option<&'static str>,
    codecs: Vec<String>,
}

impl Gateway {
    /// The Accept=yes listener belongs to PID 1. SocketUser restricts callers.
    /// Construction alone never starts the service or opens a connection.
    pub fn systemd() -> Self {
        Self {
            path: "/run/rpt-advanced-asl-gateway.sock".into(),
            uid: 0,
            pid: 1,
            station: Uuid::new_v4(),
            dial_only: false,
        }
    }

    /// A separate systemd socket grants one outbound call, no registrar or listener.
    pub fn systemd_dial() -> Self {
        Self {
            path: "/run/rpt-advanced-asl-dial.sock".into(),
            dial_only: true,
            ..Self::systemd()
        }
    }

    pub(crate) fn systemd_registration() -> Self {
        Self {
            path: "/run/rpt-advanced-asl-register.sock".into(),
            ..Self::systemd()
        }
    }

    pub(crate) fn session(&self) -> Self {
        Self {
            path: self.path.clone(),
            ..*self
        }
    }
    #[cfg(test)]
    pub(crate) fn test_listener(path: PathBuf) -> Self {
        Self {
            dial_only: false,
            ..Self::test_dial(path)
        }
    }
    #[cfg(test)]
    pub(crate) fn test_dial(path: PathBuf) -> Self {
        Self {
            path,
            uid: rptadv_station_ipc::service_uid(),
            pid: std::process::id().try_into().unwrap(),
            ..Self::systemd_dial()
        }
    }
    /// Authenticate one new process before exposing any account settings.
    /// A timeout, stale receipt or loss after sending the frame requires
    /// reconciliation by the station, never an automatic second attempt.
    pub async fn prepare(
        self,
        account: Authority,
        codecs: &[String],
        registration: Option<Registration<'_>>,
    ) -> io::Result<Prepared> {
        let role = if self.dial_only {
            Preparation::Dial
        } else {
            Preparation::Account
        };
        self.open(Some(account), codecs, registration, role).await
    }

    pub(crate) async fn prepare_registration(
        self,
        account: Authority,
        settings: Registration<'_>,
    ) -> io::Result<Prepared> {
        self.open(
            Some(account),
            &[],
            Some(settings),
            Preparation::Registration,
        )
        .await
    }

    /// Negotiate an empty grouped listener with no registrar or dial authority.
    pub async fn group(self) -> io::Result<Listener> {
        if self.dial_only {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.open(None, &[], None, Preparation::Account)
            .await?
            .activate()
            .await?
            .shared()
    }

    async fn open(
        self,
        account: Option<Authority>,
        codecs: &[String],
        registration: Option<Registration<'_>>,
        role: Preparation,
    ) -> io::Result<Prepared> {
        if self.dial_only && registration.is_some() {
            return Err(ErrorKind::InvalidInput.into());
        }
        timeout(EXCHANGE, async {
            let stream = UnixStream::connect(&self.path).await?;
            let mut channel = Channel::connect(stream, self.uid, Some(self.pid)).await?;
            let hello = channel.receive().await?;
            let worker = hello["worker"]
                .as_str()
                .and_then(|value| Uuid::parse_str(value).ok())
                .ok_or(ErrorKind::InvalidData)?;
            let mut expected = json!({"worker":worker});
            match role {
                Preparation::Account => {}
                Preparation::Dial => expected["role"] = json!("dial"),
                Preparation::Registration => expected["role"] = json!("registration"),
            }
            if worker.is_nil() || hello != expected {
                return Err(ErrorKind::InvalidData.into());
            }
            let mut grant =
                json!({"station":self.station, "worker":worker, "request_id":Uuid::new_v4()});
            if let Some(account) = account {
                grant["port_id"] = json!(Uuid::from_bytes(account.station));
                grant["account_id"] = json!(Uuid::from_bytes(account.account));
                grant["generation"] = json!(account.generation);
                let mut bytes = Zeroizing::new([0; LIMIT as usize]);
                let size = frame(account, codecs, registration, &grant, role, &mut bytes[..])?;
                channel.send_bytes(&bytes[..size]).await?;
            } else {
                grant["listener_id"] = json!(Uuid::new_v4());
                channel
                    .send(&json!({"grant":grant,"op":"prepare_group"}))
                    .await?;
            }
            let mut session = Session {
                owner: self,
                account,
                table: account.is_none().then(group::Table::default),
                channel,
                grant,
                registering: registration.is_some(),
                worker,
                sequence: 0,
                shared: false,
                attached: None,
                events: None,
                codecs: codecs.to_owned(),
            };
            session.receipt("prepared").await?;
            Ok(Prepared(session))
        })
        .await?
    }
}

/// Serialize public strings directly to the fixed frame. As with the phone
/// gateway, never place the credential in a serde value or a growing buffer.
fn frame(
    account: Authority,
    codecs: &[String],
    registration: Option<Registration<'_>>,
    grant: &Value,
    role: Preparation,
    frame: &mut [u8],
) -> io::Result<usize> {
    if account.station == [0; 16]
        || account.account == [0; 16]
        || codecs.is_empty() != (role == Preparation::Registration)
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    let op = match role {
        Preparation::Dial => "prepare_dial",
        Preparation::Account => "prepare",
        Preparation::Registration => "prepare_registration",
    };
    let mut writer = io::Cursor::new(&mut *frame);
    write!(
        writer,
        r#"{{"op":"{op}","grant":{grant},"account":{{"node":{},"port":{},"codecs":"#,
        account.wire, account.port
    )?;
    serde_json::to_writer(&mut writer, codecs)?;
    let Some(registration) = registration else {
        writer.write_all(b"}}")?;
        return Ok(writer.position() as usize);
    };
    let secret = registration.credential.expose_bytes();
    if registration.record_version == [0; 16] || !(1..=4096).contains(&secret.len()) {
        return Err(ErrorKind::InvalidInput.into());
    }
    writer.write_all(br#","registrar":{"url":"#)?;
    serde_json::to_writer(&mut writer, registration.endpoint)?;
    write!(
        writer,
        r#","interval_s":{},"record_version":"{}","credential_b64":""#,
        registration.interval_s,
        Uuid::from_bytes(registration.record_version)
    )?;
    let start = writer.position() as usize;
    let trailer = br#""}}}"#;
    let limit = frame.len().saturating_sub(trailer.len());
    let target = frame.get_mut(start..limit).ok_or(ErrorKind::InvalidInput)?;
    let count = STANDARD
        .encode_slice(secret, target)
        .map_err(|_| ErrorKind::InvalidInput)?;
    let end = start + count;
    frame[end..end + trailer.len()].copy_from_slice(trailer);
    Ok(end + trailer.len())
}

impl Session {
    async fn receipt(&mut self, state: &str) -> io::Result<()> {
        if self.channel.receive().await? != json!({"state":state,"grant":self.grant}) {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    async fn command(&mut self, op: &str) -> io::Result<()> {
        self.channel
            .send(&json!({"op":op,"grant":self.grant}))
            .await
    }

    async fn active(mut self, op: &str) -> io::Result<Active> {
        timeout(EXCHANGE, async {
            self.command(op).await?;
            let result = self.channel.receive().await?;
            let registration = match (self.registering, result["registration"].as_str()) {
                (false, Some("off")) => None,
                (true, Some("pending")) => Some(RegistrarState::Pending),
                (true, Some("retry")) => Some(RegistrarState::Retry),
                (true, Some("registered")) => Some(RegistrarState::Registered),
                _ => return Err(ErrorKind::InvalidData.into()),
            };
            if result != json!({"state":"active","grant":self.grant,"registration":result["registration"]}) {
                return Err(ErrorKind::InvalidData.into());
            }
            Ok(Active {session:self, registration})
        }).await?
    }

    async fn withdraw(mut self) -> io::Result<Gateway> {
        timeout(RETIRE, async {
            self.command("withdraw").await?;
            self.receipt("withdrawn").await?;
            Ok(self.owner)
        })
        .await?
    }
}

impl Prepared {
    /// Commit the listener and optional registrar once on this grant.
    pub async fn activate(self) -> io::Result<Active> {
        self.0.active("activate").await
    }

    /// Cancel a dormant selection with an exact worker receipt.
    pub async fn withdraw(self) -> io::Result<Gateway> {
        self.0.withdraw().await
    }
}

impl Active {
    pub(crate) fn authority(&self) -> io::Result<Authority> {
        self.session.account.ok_or(ErrorKind::InvalidInput.into())
    }

    /// Require the scalar event profile on every subsequent call under
    /// this selection. A peer that omits the profile cannot attach.
    pub fn with_events(mut self) -> Self {
        self.session.events = Some("asl-v1");
        self
    }

    /// Require source-timed egress and native receipts for the queue-backed
    /// Product peer. Legacy or partially negotiated replies cannot attach.
    pub fn with_scheduled(mut self) -> Self {
        self.session.events = Some("asl-v2");
        self
    }

    /// Last matching remote observation, or None when no registrar was selected.
    pub fn registration(&self) -> Option<RegistrarState> {
        self.registration
    }

    /// Renew before the fifteen-second command lease expires. A failed
    /// observation invalidates the previous handle and all its observations.
    pub async fn observe(self) -> io::Result<Self> {
        self.session.active("observe").await
    }

    /// Confirm that the worker released both the listener and the registrar.
    pub async fn withdraw(self) -> io::Result<Gateway> {
        self.session.withdraw().await
    }
}

/// One station-authorized ordinary numeric destination. Directory lookup,
/// identity policy and the decision to connect stay with the station.
#[derive(Clone, Copy)]
pub struct Dial<'a> {
    /// Remote node in the station's selected directory or static route.
    pub destination: &'a str,
    /// Exact resolved socket. No DNS or directory lookup occurs in the worker.
    pub address: std::net::SocketAddr,
    /// Ordered minimum, initial and maximum playout delays in milliseconds.
    pub jitter_ms: [u32; 3],
    /// Monotonic nanosecond deadline for this leg. On the dedicated dial-only
    /// socket it limits setup and the negotiated control lease then owns retirement.
    pub expires: u64,
}

/// A uniquely confirmed media attachment. Pass it to Active::supervise
/// on a non-audio executor. Only the station admits samples to a route.
pub struct Peer {
    /// New UUID for this one call on this exact worker.
    pub endpoint: Uuid,
    /// One-based attempt sequence under the listener authority.
    pub generation: u64,
    /// Negotiated codec from the selection's offered list.
    pub codec: String,
    /// PCM clock in frames per second for this attachment.
    pub rate: u32,
    jitter_ms: [u32; 3],
    /// Descriptor owner. Cancel and join on authority withdrawal or control loss.
    transport: rptadv_gateway_pcm::Worker,
    /// Bounded callback rings for this endpoint only.
    audio: rptadv_gateway_pcm::Audio,
    signals: Option<Signals>,
    scheduled: Option<Scheduled>,
}

impl Active {
    /// Dial once and recheck the station's live decision before descriptor
    /// transfer and publication. An explicit refusal retains the listener.
    /// Any ambiguous receipt or cancellation instead withdraws this session.
    pub async fn dial(
        mut self,
        dial: Dial<'_>,
        mut current: impl FnMut() -> bool,
    ) -> io::Result<(Self, Option<Peer>)> {
        // Preserve the existing standalone operand bound before JSON allocation.
        if !(1..=63).contains(&dial.destination.len()) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut authorize = || {
            (current() && rptadv_gateway_pcm::now_ns() < dial.expires)
                .then_some(())
                .ok_or(ErrorKind::PermissionDenied)
        };
        let session = &mut self.session;
        let (endpoint, sequence) = session.next()?;
        let mut request = json!({
            "endpoint":endpoint,"sequence":sequence,"destination":dial.destination,
            "address":dial.address,"expires":dial.expires,"jitter_ms":dial.jitter_ms
        });
        if session.owner.dial_only {
            request["lease"] = json!("supervised");
        }
        // Four seconds of native setup plus bounded descriptor delivery and receipts.
        let peer = timeout(Duration::from_secs(7), async {
            authorize()?;
            session.request("dial",request).await?;
            let result = session.channel.receive().await?;
            let receipt =
                json!({"grant":session.grant,"endpoint":endpoint,"sequence":sequence,"state":"refused"});
            if result == receipt {
                return Ok::<_, io::Error>(None);
            }
            session
                .attach(endpoint, dial.expires, dial.jitter_ms, result, receipt, authorize)
                .await
                .map(Some)
        })
        .await??;
        Ok((self, peer))
    }
}

impl Session {
    async fn request(&mut self, operation: &str, mut body: Value) -> io::Result<()> {
        if let Some(profile) = self.events {
            body["events"] = json!(profile);
        }
        self.channel
            .send(&json!({"grant":self.grant,"op":{(operation):body}}))
            .await
    }

    fn next(&mut self) -> io::Result<(Uuid, u64)> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(ErrorKind::InvalidInput)?;
        Ok((Uuid::new_v4(), self.sequence))
    }

    async fn attach(
        &mut self,
        endpoint: Uuid,
        expires: u64,
        jitter_ms: [u32; 3],
        result: Value,
        mut receipt: Value,
        mut authorize: impl FnMut() -> Result<(), ErrorKind>,
    ) -> io::Result<Peer> {
        let sequence = self.sequence;
        let codec = result["codec"]
            .as_str()
            .filter(|codec| self.codecs.iter().any(|allowed| allowed == *codec))
            .ok_or(ErrorKind::InvalidData)?;
        let rate = result["rate"]
            .as_u64()
            .filter(|hz| (8000..=48000).contains(hz))
            .ok_or(ErrorKind::InvalidData)? as u32;
        receipt["state"] = json!("answered");
        receipt["codec"] = json!(codec);
        receipt["rate"] = json!(rate);
        if let Some(profile) = self.events {
            receipt["events"] = json!(profile);
        }
        let origin = if self.events == Some("asl-v2") {
            let now = rptadv_gateway_pcm::now_ns();
            let origin = result["origin_ns"]
                .as_u64()
                .filter(|origin| *origin <= now)
                .ok_or(ErrorKind::InvalidData)?;
            receipt["origin_ns"] = json!(origin);
            Some(origin)
        } else {
            None
        };
        let expires = if self.owner.dial_only {
            receipt["lease"] = json!("supervised");
            u64::MAX
        } else if self.shared {
            u64::MAX
        } else {
            expires
        };
        if result != receipt {
            return Err(ErrorKind::InvalidData.into());
        }
        authorize()?;
        let attachment = rptadv_gateway_pcm::Grant {
            station: self.owner.station,
            worker: self.worker,
            endpoint,
            generation: sequence,
            rate,
            expires,
            uplink: 0,
            downlink: 0,
        };
        let offer = attachment.offer(self.channel.as_ref())?;
        receipt["state"] = json!("attached");
        if self.channel.receive().await? != receipt {
            return Err(ErrorKind::InvalidData.into());
        }
        let (mut transport, audio) = offer.confirm()?;
        let signals = self
            .events
            .map(|_| transport.events())
            .transpose()?
            .map(Signals::new);
        let scheduled = origin
            .map(|origin| {
                transport.scheduled_sender().map(|sender| Scheduled {
                    origin,
                    expires,
                    sender,
                })
            })
            .transpose()?;
        authorize()?;
        self.attached = Some((endpoint, sequence));
        Ok(Peer {
            endpoint,
            generation: sequence,
            jitter_ms,
            codec: codec.to_owned(),
            rate,
            transport,
            audio,
            signals,
            scheduled,
        })
    }
}

/// Numeric source identity from one incoming IAX NEW datagram.
/// Verify against the station directory before returning a proof.
pub struct Caller {
    /// Numeric remote label as presented by the protocol peer.
    pub remote: String,
    /// Actual transport source address observed by the worker.
    pub source: std::net::IpAddr,
}

impl Active {
    /// Admit at most one caller during a bounded listener turn. Keep the
    /// station's admission proof private and return it alongside the exact
    /// attachment for final adoption. Dropping an unused proof must cancel
    /// the reservation. Run authorization off the station audio callback.
    pub async fn listen<P, F: Future<Output = Option<P>>>(
        self,
        jitter_ms: [u32; 3],
        expires: u64,
        authorize: impl FnOnce(Caller) -> F,
        current: impl FnMut(&P) -> bool,
    ) -> io::Result<(Self, Option<(Peer, P)>)> {
        self.listen_on(jitter_ms, expires, |_, caller| authorize(caller), current)
            .await
    }

    async fn listen_on<P, F: Future<Output = Option<P>>>(
        mut self,
        jitter_ms: [u32; 3],
        expires: u64,
        authorize: impl FnOnce(Authority, Caller) -> F,
        mut current: impl FnMut(&P) -> bool,
    ) -> io::Result<(Self, Option<(Peer, P)>)> {
        let session = &mut self.session;
        let (endpoint, sequence) = session.next()?;
        let check = || {
            (rptadv_gateway_pcm::now_ns() < expires)
                .then_some(())
                .ok_or(ErrorKind::PermissionDenied)
        };
        check()?;
        let receive = async {
            let mut body = json!({"endpoint":endpoint,"sequence":sequence,"expires":expires});
            let mut receipt = json!({"grant":session.grant,"endpoint":endpoint,"sequence":sequence,"state":"refused"});
            if session.shared {
                body["lease"] = json!("shared");
                receipt["lease"] = json!("shared");
            }
            if let Some(table) = &session.table {
                let ticket = table.current()?.ticket();
                body["ticket"] = json!(ticket);
                receipt["ticket"] = json!(ticket);
            } else {
                body["jitter_ms"] = json!(jitter_ms);
            }
            session.request("listen", body).await?;
            let ready = session.channel.receive().await?;
            if ready == receipt {
                return Ok::<_, io::Error>(None);
            }
            let mut query = receipt.clone();
            query["state"] = json!("listening");
            if ready != query {
                return Err(ErrorKind::InvalidData.into());
            }
            let identity = session.channel.receive().await?;
            if identity == receipt {
                return Ok(None);
            }
            let remote = identity["remote"]
                .as_str()
                .filter(|remote| {
                    (1..=63).contains(&remote.len()) && remote.bytes().all(|d| d.is_ascii_digit())
                })
                .ok_or(ErrorKind::InvalidData)?;
            let source = identity["source"]
                .as_str()
                .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
                .ok_or(ErrorKind::InvalidData)?;
            query["state"] = json!("authorize");
            query["remote"] = json!(remote);
            query["source"] = json!(source);
            let (local, jitter_ms) = if let Some(table) = &session.table {
                let (row, codecs) = table.current()?.resolve(&identity, remote)?;
                query["port_id"] = json!(Uuid::from_bytes(row.authority.station));
                session.codecs = codecs;
                (row.authority, row.jitter_ms)
            } else {
                (session.account.ok_or(ErrorKind::InvalidInput)?, jitter_ms)
            };
            if identity != query {
                return Err(ErrorKind::InvalidData.into());
            }
            check()?;
            let proof = match timeout(
                Duration::from_millis(750),
                authorize(
                    local,
                    Caller {
                        remote: remote.into(),
                        source,
                    },
                ),
            )
            .await
            {
                Ok(result) => result,
                Err(_) if session.shared => None,
                Err(error) => return Err(error.into()),
            };
            let mut recheck = || {
                check()?;
                proof
                    .as_ref()
                    .filter(|token| current(token))
                    .map(|_| ())
                    .ok_or(ErrorKind::PermissionDenied)
            };
            query["state"] = json!(if recheck().is_ok() { "allow" } else { "deny" });
            session.channel.send(&query).await?;
            let result = session.channel.receive().await?;
            if result == receipt {
                return Ok(None);
            }
            if query["state"] != "allow" {
                return Err(ErrorKind::InvalidData.into());
            }
            if session.table.is_some() {
                receipt["port_id"] = query["port_id"].clone();
            }
            let peer = session
                .attach(endpoint, expires, jitter_ms, result, receipt, recheck)
                .await?;
            Ok(proof.map(|proof| (peer, proof)))
        };
        let attached = timeout(Duration::from_secs(4), receive).await??;
        Ok((self, attached))
    }
}

/// Optional callback-safe queues. Only a single station-approved DTMF digit
/// can be outstanding. Remote key state is an observation and grants no TX.
pub struct Signals {
    events: rptadv_gateway_pcm::Events,
    sequence: u64,
    pending: Option<(u64, u64)>,
}

impl Signals {
    pub(crate) fn new(events: rptadv_gateway_pcm::Events) -> Self {
        Self {
            events,
            sequence: 0,
            pending: None,
        }
    }

    /// Queue a digit with an absolute monotonic deadline. Return its local
    /// token on admission. An expired or lost receipt must never cause replay.
    pub fn digit(&mut self, now: u64, symbol: u8, expires: u64) -> Option<u64> {
        if self.pending.is_some_and(|(_, deadline)| now < deadline) {
            return None;
        }
        let token = self.sequence.checked_add(1)?;
        let event = rptadv_gateway_pcm::Event {
            kind: rptadv_gateway_pcm::Kind::Digit(symbol),
            token,
            expires,
        };
        if !self.events.send(now, event) {
            return None;
        }
        self.sequence = token;
        self.pending = Some((token, expires));
        Some(token)
    }

    /// Read a remote digit, remote key transition or the exact current
    /// provider receipt. No socket, allocation or waiting on this path.
    pub fn receive(&mut self, now: u64) -> Option<rptadv_gateway_pcm::Event> {
        self.next(now)
            .filter(|ev| !matches!(ev.kind, rptadv_gateway_pcm::Kind::Audio(_)))
    }

    pub(crate) fn next(&mut self, now: u64) -> Option<rptadv_gateway_pcm::Event> {
        use rptadv_gateway_pcm::Kind;
        let event = self.events.receive(now)?;
        match event.kind {
            Kind::Audio(_) | Kind::Digit(_) | Kind::Key(_) => Some(event),
            Kind::DigitReceipt(_) if self.pending == Some((event.token, event.expires)) => {
                self.pending = None;
                Some(event)
            }
            _ => None,
        }
    }
}

pub(crate) struct Scheduled {
    pub(crate) sender: rptadv_gateway_pcm::ScheduledSender,
    pub(crate) origin: u64,
    pub(crate) expires: u64,
}

/// One published endpoint. No station audio callback owns a socket.
pub struct Route {
    /// Exact endpoint grant to revoke when this route ends.
    pub endpoint: Uuid,
    /// Generation under the confirmed listener.
    pub generation: u64,
    /// Codec negotiated by the worker.
    pub codec: String,
    /// Both sample counters use the negotiated rate.
    pub rate: u32,
    /// Callback-safe bounded queues, invalidated on loss of the owner.
    pub audio: rptadv_gateway_pcm::Audio,
    /// Only present after exact event negotiation on this endpoint.
    pub signals: Option<Signals>,
    pub(crate) scheduled: Option<Scheduled>,
    pub(crate) jitter_ms: [u32; 3],
    /// Negotiated scheduled calls accept changes through the station transaction.
    pub playout: Option<playout::PlayoutControl>,
}

impl Active {
    // The same grant and immutable tuple must be confirmed by the native owner.
    // A lost reply drops the supervisor and the pending local receipt.
    async fn edit(
        mut self,
        endpoint: Uuid,
        generation: u64,
        id: u64,
        command: playout::Command,
    ) -> io::Result<Self> {
        let change =
            json!({"endpoint":endpoint,"sequence":generation,"id":id,"jitter_ms":command.tuple()});
        let grant = &self.session.grant;
        let channel = &mut self.session.channel;
        let receipt = timeout(EXCHANGE, async {
            channel
                .send(&json!({"grant":grant,"op":{"playout":change}}))
                .await?;
            channel.receive().await
        })
        .await??;
        let mut expected = json!({"grant":grant,"state":"applied","playout":change});
        let applied = receipt == expected;
        if !applied {
            expected["state"] = json!("refused");
            if receipt != expected {
                return Err(ErrorKind::InvalidData.into());
            }
        }
        command.complete(applied);
        Ok(self)
    }

    fn adopt(
        &mut self,
        peer: Peer,
    ) -> io::Result<(rptadv_gateway_pcm::Worker, Route, Option<playout::Receiver>)> {
        if self.session.attached.take() != Some((peer.endpoint, peer.generation)) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let (changes, playout) = peer
            .scheduled
            .as_ref()
            .map(|_| playout::Receiver::pair())
            .unzip();
        let route = Route {
            endpoint: peer.endpoint,
            generation: peer.generation,
            jitter_ms: peer.jitter_ms,
            codec: peer.codec,
            rate: peer.rate,
            audio: peer.audio,
            signals: peer.signals,
            scheduled: peer.scheduled,
            playout,
        };
        Ok((peer.transport, route, changes))
    }

    /// Drive one confirmed call on a non-audio executor. The station must
    /// keep routing and TX authorization current and end the route future
    /// on revocation. Cancelling this task drops control and both queues.
    /// No observation, attachment or dial is retried after a lost receipt.
    pub async fn supervise<F: Future<Output = ()>>(
        mut self,
        peer: Peer,
        publish: impl FnOnce(Route) -> F,
    ) -> io::Result<Self> {
        let (worker, route, changes) = self.adopt(peer)?;
        let endpoint = route.endpoint;
        let generation = route.generation;
        let mut id = 0u64;
        let connection = pump(worker, route, publish);
        tokio::pin!(connection);
        loop {
            let change = tokio::select! {
                biased;
                ()=&mut connection=>return self.observe().await,
                edit=async{changes.as_ref().unwrap().next().await},if changes.is_some()=>Some(edit),
                _=tokio::time::sleep(Duration::from_secs(5))=>None,
            };
            // The PCM pump must keep moving even while awaiting a paused
            // worker. Retire it immediately if the station revokes the route.
            // Always finish the outstanding read before reusing that stream.
            let pending = async {
                if let Some(edit) = change {
                    id = id.checked_add(1).ok_or(ErrorKind::InvalidInput)?;
                    self.edit(endpoint, generation, id, edit).await
                } else {
                    self.observe().await
                }
            };
            tokio::pin!(pending);
            tokio::select! {
                biased;
                ()=&mut connection=>return pending.await,
                admitted=&mut pending=>self=admitted?,
            }
        }
    }
}

// Reject immediate descriptor loss or an already expired grant before
// handing the callback side to the station.
async fn pump<F: Future<Output = ()>>(
    worker: rptadv_gateway_pcm::Worker,
    route: Route,
    publish: impl FnOnce(Route) -> F,
) {
    tokio::select! {
        biased;
        _=worker.run()=>{},
        ()=async move {publish(route).await}=>{},
    }
}

//! Connection to an independently supervised WebRTC worker.
use super::{
    Direction, Fault, MAX_CANDIDATE_BYTES, MAX_CANDIDATES, MAX_SDP_BYTES, Observed, SecretBytes,
    State, bounded,
};
use crate::configuration_private::decode_secret_json_string;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use uuid::Uuid;

mod attachments;
mod dispatcher;
pub(in crate::management) use dispatcher::Gateway;
pub(crate) use dispatcher::Setup;
mod media;
mod owner;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireKey {
    port: Uuid,
    session: Uuid,
    ice_generation: u64,
}

impl WireKey {
    fn validate(self) -> Result<Self, Fault> {
        if self.port.is_nil() || self.session.is_nil() || self.ice_generation == 0 {
            Err(Fault::Unavailable)
        } else {
            Ok(self)
        }
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Route {
    key: WireKey,
    binding: Uuid,
    direction: Direction,
    station_generation: u64,
    endpoint: Option<Uuid>,
}

struct Session {
    key: WireKey,
    binding: Uuid,
    state: State,
}

impl Session {
    fn matches(&self, key: WireKey, binding: Uuid) -> bool {
        self.key == key && self.binding == binding
    }
}

enum Reply {
    Session(Session),
    Candidates(WireKey, Vec<Option<SecretBytes>>),
    Fault(Fault),
    Ok,
    Routes(Vec<attachments::Report>),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Received<'a> {
    Session {
        key: WireKey,
        binding: Uuid,
        phase: &'a str,
        #[serde(borrow)]
        answer: Option<&'a RawValue>,
    },
    Candidates {
        key: WireKey,
        #[serde(borrow)]
        items: Vec<Option<&'a RawValue>>,
    },
    Fault(&'a str),
    Ok(bool),
    Routes(Vec<attachments::Report>),
}

fn secret(raw: &RawValue, limit: usize) -> Result<SecretBytes, Fault> {
    let bytes = decode_secret_json_string(raw.get().as_bytes()).map_err(|_| Fault::Unavailable)?;
    bounded(&bytes, limit).map_err(|_| Fault::Unavailable)?;
    Ok(bytes)
}

// Reject duplicate fields before decoding into a typed response. SDP and ICE
// credentials only leave the receive buffer inside zeroizing containers.
fn decode(bytes: &[u8]) -> Result<Reply, Fault> {
    rptadv_json::decode_borrowed(bytes).map_err(|_| Fault::Unavailable)?;
    match serde_json::from_slice(bytes).map_err(|_| Fault::Unavailable)? {
        Received::Session {
            key,
            binding,
            phase,
            answer,
        } if !binding.is_nil() => {
            let answer = answer.map(|raw| secret(raw, MAX_SDP_BYTES)).transpose()?;
            let state = match (phase, answer) {
                ("pending", answer) => State::Pending(answer),
                ("active", Some(answer)) => State::Active(answer),
                ("closed", None) => State::Closed,
                _ => return Err(Fault::Unavailable),
            };
            Ok(Reply::Session(Session {
                key: key.validate()?,
                binding,
                state,
            }))
        }
        Received::Candidates { key, items } if items.len() <= MAX_CANDIDATES => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if matches!(out.last(), Some(None)) {
                    return Err(Fault::Unavailable);
                }
                out.push(
                    item.map(|raw| secret(raw, MAX_CANDIDATE_BYTES))
                        .transpose()?,
                );
            }
            Ok(Reply::Candidates(key.validate()?, out))
        }
        Received::Fault(code) => Ok(Reply::Fault(match code {
            "conflict" => Fault::Conflict,
            "forbidden" => Fault::Forbidden,
            "gone" => Fault::Gone,
            "invalid" => Fault::Invalid,
            "missing" => Fault::Missing,
            "too_large" => Fault::TooLarge,
            "unavailable" => Fault::Unavailable,
            _ => return Err(Fault::Unavailable),
        })),
        Received::Ok(true) => Ok(Reply::Ok),
        Received::Routes(routes) => Ok(Reply::Routes(routes)),
        _ => Err(Fault::Unavailable),
    }
}

use rptadv_peer_support::https::BrowserPrincipal;

struct Decision {
    browser: BrowserPrincipal,
    closed: bool,
    principal: Uuid,
    route: Route,
    revision: String,
    until: Instant,
}

#[derive(Default)]
struct Grants(HashMap<Uuid, Decision>);

impl Grants {
    fn admit(
        &mut self,
        route: &Route,
        principal: Uuid,
        browser: &BrowserPrincipal,
        live: &Observed,
        now: Instant,
    ) -> Result<(), Fault> {
        let key = route.key.validate()?;
        let revision = live.active_revision.as_ref().ok_or(Fault::Unavailable)?;
        if principal.is_nil()
            || route.binding.is_nil()
            || route.station_generation == 0
            || !live.status_ready
            || live.owners.get(&key.port.into()) != Some(&route.station_generation)
            || route.endpoint.is_some()
            || key.ice_generation != 1
            || self.0.contains_key(&key.session)
        {
            return Err(Fault::Forbidden);
        }
        self.0.try_reserve(1).map_err(|_| Fault::Unavailable)?;
        self.0.insert(
            key.session,
            Decision {
                principal,
                browser: browser.clone(),
                closed: false,
                route: *route,
                revision: revision.clone(),
                until: now + Duration::from_secs(60),
            },
        );
        Ok(())
    }
    fn permits(&self, route: &Route, live: &Observed, now: Instant) -> bool {
        self.0.get(&route.key.session).is_some_and(|d| {
            !d.closed
                && d.route.key == route.key
                && d.route.binding == route.binding
                && d.route.direction == route.direction
                && d.route.station_generation == route.station_generation
                && live.status_ready
                && live.active_revision.as_ref() == Some(&d.revision)
                && live.owners.get(&route.key.port.into()) == Some(&route.station_generation)
                && now < d.until
        })
    }
    fn check_owner(&self, key: WireKey, principal: Uuid) -> Result<(), Fault> {
        if self
            .0
            .get(&key.session)
            .is_some_and(|d| d.route.key == key && d.principal == principal)
        {
            Ok(())
        } else {
            Err(Fault::Forbidden)
        }
    }
    fn browser(
        &self,
        port: Uuid,
        session: Uuid,
        browser: &BrowserPrincipal,
    ) -> Result<&Decision, Fault> {
        let row = self.0.get(&session).ok_or(Fault::Missing)?;
        if row.route.key.port != port || &row.browser != browser {
            return Err(Fault::Forbidden);
        }
        Ok(row)
    }

    fn reauthorize(
        &mut self,
        previous: WireKey,
        next: WireKey,
        principal: Uuid,
        live: &Observed,
        now: Instant,
    ) -> Result<(), Fault> {
        self.check_owner(previous, principal)?;
        if previous.port != next.port
            || previous.session != next.session
            || !(previous == next
                || previous.ice_generation.checked_add(1) == Some(next.ice_generation))
        {
            return Err(Fault::Conflict);
        }
        let row = self.0.get(&previous.session).ok_or(Fault::Gone)?;
        if !self.permits(&row.route, live, now) {
            return Err(Fault::Gone);
        }
        let row = self.0.get_mut(&previous.session).expect("checked session");
        row.route.key = next;
        row.until = now + Duration::from_secs(60);
        Ok(())
    }

    // Retain closed bindings until the worker's discovery window expires.
    // This permits an exact, repeated close without reauthorizing audio.
    fn close(&mut self, key: WireKey) {
        if let Some(row) = self
            .0
            .get_mut(&key.session)
            .filter(|row| row.route.key == key)
        {
            row.closed = true;
        }
    }

    fn expire(&mut self, now: Instant) {
        self.0.retain(|_, row| now < row.until);
    }
}

type Control = rptadv_station_ipc::Channel<2_097_152>;
const EXCHANGE: Duration = Duration::from_millis(1500);

#[derive(Serialize)]
struct View<'a> {
    status_ready: bool,
    active_revision: Option<&'a str>,
    owners: std::collections::BTreeMap<Uuid, u64>,
}

impl<'a> From<&'a Observed> for View<'a> {
    fn from(live: &'a Observed) -> Self {
        Self {
            status_ready: live.status_ready,
            active_revision: live.active_revision.as_deref(),
            owners: live
                .owners
                .iter()
                .map(|(key, n)| (key.uuid(), *n))
                .collect(),
        }
    }
}

use rptadv_gateway_media_sdk::{Audio, Offer, PcmGrant, Pump as Worker, Sdk};
use std::{os::fd::AsFd, path::Path, sync::OnceLock};

#[derive(Clone, Serialize)]
struct Grant {
    station: Uuid,
    worker: Uuid,
    endpoint: Uuid,
    generation: u64,
    downlink: u64,
    uplink: u64,
    rate: u32,
    expires: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Command<'a> {
    Offer {
        principal: Uuid,
        port: Uuid,
        listen: bool,
        ptt: bool,
        direction: Direction,
        sdp: &'a str,
    },
    Get {
        principal: Uuid,
        port: Uuid,
        session: Uuid,
    },
    Renew {
        principal: Uuid,
        key: WireKey,
        listen: bool,
        ptt: bool,
    },
    Restart {
        principal: Uuid,
        key: WireKey,
        listen: bool,
        ptt: bool,
        sdp: &'a str,
    },
    Close {
        principal: Uuid,
        key: WireKey,
    },
    Candidates {
        principal: Uuid,
        port: Uuid,
        session: Uuid,
    },
    Candidate {
        principal: Uuid,
        key: WireKey,
        sequence: usize,
        contents: Option<&'a str>,
    },
    Revalidate {
        principal: Uuid,
        port: Uuid,
        listen: bool,
        ptt: bool,
    },
    Refresh {
        active: View<'a>,
    },
    Routes {},
    Install {
        key: WireKey,
        grant: Grant,
        muted: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        release: Option<bool>,
    },
    Extend {
        key: WireKey,
        grant: Grant,
    },
    Mute {
        key: WireKey,
        endpoint: Uuid,
        muted: bool,
    },
    Reject {
        key: WireKey,
    },
    Stop {},
}

#[derive(Serialize)]
struct Start<'a> {
    station: Uuid,
    active: View<'a>,
    rtc: Policy<'a>,
}

#[derive(Serialize)]
struct Policy<'a> {
    version: u8,
    bind: std::net::IpAddr,
    turn: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    worker: Uuid,
    bind: std::net::IpAddr,
    turn: Option<String>,
}

struct Link {
    station: Uuid,
    worker: Uuid,
    channel: Option<Control>,
    parent_routes_eof: bool,
    bind: std::net::IpAddr,
    turn: Option<String>,
}

impl Reply {
    fn ok(self) -> Result<(), Fault> {
        match self {
            Self::Ok => Ok(()),
            Self::Fault(f) => Err(f),
            _ => Err(Fault::Unavailable),
        }
    }
}

impl Link {
    #[cfg(test)]
    async fn open(
        stream: tokio::net::UnixStream,
        uid: u32,
        pid: Option<i32>,
        station: Uuid,
        live: &Observed,
    ) -> Result<Self, Fault> {
        Self::configured(
            stream,
            uid,
            pid,
            station,
            live,
            std::net::Ipv4Addr::LOCALHOST.into(),
            None,
        )
        .await
    }

    async fn configured(
        stream: tokio::net::UnixStream,
        uid: u32,
        pid: Option<i32>,
        station: Uuid,
        live: &Observed,
        bind: std::net::IpAddr,
        turn: Option<&str>,
    ) -> Result<Self, Fault> {
        tokio::time::timeout(EXCHANGE, async {
            let mut channel = Control::connect(stream, uid, pid)
                .await
                .map_err(|_| Fault::Unavailable)?;
            channel
                .send(&Start {
                    station,
                    active: live.into(),
                    rtc: Policy {
                        version: 1,
                        bind,
                        turn,
                    },
                })
                .await
                .map_err(|_| Fault::Unavailable)?;
            let reply = channel.receive().await.map_err(|_| Fault::Unavailable)?;
            let Hello { worker, bind, turn } =
                serde_json::from_value(reply).map_err(|_| Fault::Unavailable)?;
            if worker.is_nil() || worker == station {
                return Err(Fault::Unavailable);
            }
            Ok(Self {
                station,
                worker,
                channel: Some(channel),
                parent_routes_eof: false,
                bind,
                turn,
            })
        })
        .await
        .map_err(|_| Fault::Unavailable)?
    }

    async fn install(
        &mut self,
        key: WireKey,
        grant: &Grant,
        muted: bool,
        transceive: bool,
    ) -> Result<((Worker, Audio), Option<tokio::net::UnixStream>), Fault> {
        if grant.station != self.station || grant.worker != self.worker {
            return Err(Fault::Forbidden);
        }
        let op = Command::Install {
            key,
            grant: grant.clone(),
            muted,
            release: transceive.then_some(true),
        };
        let (reply, offer) = self.transact(&op).await?;
        reply.ok()?;
        let (offer, release) = offer.ok_or(Fault::Unavailable)?;
        offer.confirm().map(|pair| (pair, release)).map_err(|_| {
            self.channel = None;
            Fault::Unavailable
        })
    }

    async fn exchange(&mut self, op: &Command<'_>) -> Result<Reply, Fault> {
        Ok(self.transact(op).await?.0)
    }

    // I/O and decoding errors retire the stream. A timed-out operation may
    // already have taken effect, so neither its header nor its descriptor
    // may be retried on the following exchange.
    async fn transact(
        &mut self,
        op: &Command<'_>,
    ) -> Result<(Reply, Option<(Offer, Option<tokio::net::UnixStream>)>), Fault> {
        let mut channel = self.channel.take().ok_or(Fault::Unavailable)?;
        let result = tokio::time::timeout(EXCHANGE, async {
            #[cfg(test)]
            let sent = match ROUTES_SEND_TEST_FAULT.with(|fault| fault.borrow_mut().take()) {
                Some(error) => Err(error),
                None => channel.send(op).await,
            };
            #[cfg(not(test))]
            let sent = channel.send(op).await;
            if let Err(error) = sent {
                // A worker can exit between polls. A broken pipe alone cannot
                // distinguish a clean close from a partial response.
                if matches!(op, Command::Routes {})
                    && error.kind() == std::io::ErrorKind::BrokenPipe
                {
                    self.parent_routes_eof =
                        matches!(channel.receive_frame_or_reset().await, Ok(None));
                }
                return Err(Fault::Unavailable);
            }
            let offer = if let Command::Install { grant, release, .. } = op {
                let socket = channel.as_ref();
                let release = if *release == Some(true) {
                    let sideband = sdk()?
                        .require_release_sideband()
                        .map_err(|_| Fault::Unavailable)?;
                    let (local, child) =
                        tokio::net::UnixStream::pair().map_err(|_| Fault::Unavailable)?;
                    socket
                        .async_io(tokio::io::Interest::WRITABLE, || {
                            sideband.offer(socket.as_fd(), child.as_fd())
                        })
                        .await
                        .map_err(|_| Fault::Unavailable)?;
                    Some(local)
                } else {
                    None
                };
                Some((
                    socket
                        .async_io(tokio::io::Interest::WRITABLE, || {
                            sdk()
                                .map_err(|_| std::io::ErrorKind::NotConnected.into())
                                .and_then(|native| native.offer(socket.as_fd(), &grant.pcm()))
                        })
                        .await
                        .map_err(|_| Fault::Unavailable)?,
                    release,
                ))
            } else {
                None
            };
            let frame = if matches!(op, Command::Routes {}) {
                channel.receive_frame_or_reset().await
            } else {
                channel.receive_frame().await
            }
            .map_err(|_| Fault::Unavailable)?;
            let Some(bytes) = frame else {
                // Only a read-only request with an EOF before any frame byte
                // can testify to a clean parent loss without an uncertain mutation.
                self.parent_routes_eof = matches!(op, Command::Routes {});
                return Err(Fault::Unavailable);
            };
            Ok::<_, Fault>((decode(&bytes)?, offer))
        })
        .await
        .map_err(|_| Fault::Unavailable)??;
        self.channel = Some(channel);
        Ok(result)
    }
}

impl Grant {
    fn pcm(&self) -> PcmGrant {
        PcmGrant {
            station: *self.station.as_bytes(),
            worker: *self.worker.as_bytes(),
            endpoint: *self.endpoint.as_bytes(),
            generation: self.generation,
            downlink: self.downlink,
            uplink: self.uplink,
            rate: self.rate,
            expires: self.expires,
        }
    }
}

fn sdk() -> Result<&'static Sdk, Fault> {
    static NATIVE: OnceLock<Sdk> = OnceLock::new();
    if let Some(sdk) = NATIVE.get() {
        return Ok(sdk);
    }
    // SAFETY: the packaged service loads only the versioned installed PCM provider.
    let sdk = unsafe { Sdk::load_verified(Path::new("librptadv_gateway_pcm.so.1")) }
        .map_err(|_| Fault::Unavailable)?;
    sdk.require_worker().map_err(|_| Fault::Unavailable)?;
    sdk.require_timed_pcm().map_err(|_| Fault::Unavailable)?;
    let _ = NATIVE.set(sdk);
    NATIVE.get().ok_or(Fault::Unavailable)
}

fn now_ns() -> u64 {
    sdk().expect("prepared RTC station PCM provider").now_ns()
}

async fn run_pcm(mut worker: impl std::borrow::BorrowMut<Worker>) -> std::io::Result<()> {
    loop {
        worker.borrow_mut().turn(now_ns())?;
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[cfg(test)]
thread_local! {
    static ROUTES_SEND_TEST_FAULT: std::cell::RefCell<Option<std::io::Error>> =
        const { std::cell::RefCell::new(None) };
}

/// A local unconnected stream elicits a genuine kernel I/O rejection.
#[cfg(test)]
fn unconnected_test_stream() -> tokio::net::UnixStream {
    use std::os::fd::FromRawFd;
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    assert!(fd >= 0);
    let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
    tokio::net::UnixStream::from_std(socket).unwrap()
}

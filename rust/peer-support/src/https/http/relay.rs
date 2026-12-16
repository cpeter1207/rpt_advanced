//! Typed frames on the private API socket. Only the authenticated API peer
//! supplies these fields. The station derives the actor from its own trust
//! policy and the admitted TLS chain, never from a forwarded identity header.
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

type Fields = Vec<(String, String)>;

fn encode_headers(headers: &HeaderMap) -> Fields {
    headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), STANDARD.encode(value.as_bytes())))
        .collect()
}

fn decode_headers(fields: Fields) -> Result<HeaderMap, StatusCode> {
    let mut headers = HeaderMap::new();
    let mut left = HEADER_BYTES;
    if fields.len() > HEADERS {
        return Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
    }
    for (key, bytes) in fields {
        let key = key
            .parse::<HeaderName>()
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let bytes = STANDARD
            .decode(bytes)
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        left = left
            .checked_sub(key.as_str().len() + bytes.len())
            .ok_or(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE)?;
        let value = HeaderValue::from_bytes(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
        headers.append(key, value);
    }
    Ok(headers)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    method: String,
    target: String,
    headers: Fields,
    body: Zeroizing<String>,
    browser: Option<(String, String, Option<String>)>,
    credential: Option<Zeroizing<String>>,
    status_upgrade: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    projection: bool,
}

impl From<HttpInput> for Call {
    fn from(input: HttpInput) -> Self {
        Self {
            method: input.method.to_string(),
            target: input.target.to_string(),
            headers: encode_headers(&input.headers),
            body: Zeroizing::new(STANDARD.encode(input.body.as_bytes())),
            browser: input
                .browser_principal
                .map(|p| (p.issuer, p.subject, p.username)),
            credential: input.api_credential,
            status_upgrade: input.status_upgrade,
            projection: input.projection,
        }
    }
}

impl Call {
    fn admit(self) -> Result<HttpInput, StatusCode> {
        let method = self
            .method
            .parse::<Method>()
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let path = target(&self.target.parse().map_err(|_| StatusCode::BAD_REQUEST)?)?;
        let headers = decode_headers(self.headers)?;
        if headers.keys().any(|key| !FORWARDED.contains(key)) {
            return Err(StatusCode::BAD_REQUEST);
        }
        if self.browser.is_some() && self.credential.is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        if self.projection && (method != Method::GET || self.status_upgrade) {
            return Err(StatusCode::BAD_REQUEST);
        }
        if self.status_upgrade
            && (method != Method::GET || !path.path().ends_with("/status/stream/"))
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let (limit, _) = body_limits(&method, &path, &headers)?;
        let body = Zeroizing::new(
            STANDARD
                .decode(self.body.as_bytes())
                .map_err(|_| StatusCode::BAD_REQUEST)?,
        );
        if body.len() > limit {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        Ok(HttpInput {
            method,
            target: path,
            headers,
            body: RequestBody(body),
            browser_principal: self
                .browser
                .map(|(issuer, subject, username)| BrowserPrincipal {
                    issuer,
                    subject,
                    username,
                }),
            api_credential: self.credential,
            status_upgrade: self.status_upgrade,
            projection: self.projection,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    status: u16,
    headers: Fields,
    body: Zeroizing<String>,
}

impl From<Response<Vec<u8>>> for Reply {
    fn from(response: Response<Vec<u8>>) -> Self {
        let (parts, body) = response.into_parts();
        Self {
            status: parts.status.as_u16(),
            headers: encode_headers(&parts.headers),
            body: Zeroizing::new(STANDARD.encode(Zeroizing::new(body).as_slice())),
        }
    }
}

impl Reply {
    fn restore(self) -> Result<Response<Vec<u8>>, StatusCode> {
        let body = STANDARD
            .decode(self.body.as_bytes())
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        if body.len() > RESPONSE_BYTES {
            return Err(StatusCode::BAD_GATEWAY);
        }
        let mut response = Response::new(body);
        *response.status_mut() =
            StatusCode::from_u16(self.status).map_err(|_| StatusCode::BAD_GATEWAY)?;
        *response.headers_mut() = decode_headers(self.headers)?;
        Ok(response)
    }
}

use crate::https::{
    ADMISSION, ConnectionOwner, ConnectionProof, CoordinatorInbox, REPLY, Snapshot, State,
};
use rptadv_station_ipc::Channel;
use std::{collections::VecDeque, io};
use tokio::{net::UnixStream, sync::Notify};

// The largest HTTP document is a six-MiB announcement. Allow its base64
// encoding and bounded request metadata, without increasing any HTTP limit.
pub(in crate::https) type Link = Channel<{ 8 * 1024 * 1024 + 128 * 1024 }>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Certificates {
    chain: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Delivery {
    Http(Reply),
    Read(PublicRead),
    Status,
}

/// A station-approved read. No authentication material, unredacted store or write request crosses back.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicRead {
    /// Revision for the public validator. Empty for an operation receipt.
    pub revision: String,
    /// Station-selected public routes and stream capabilities.
    pub inventory: serde_json::Value,
    /// Only public fields may be sent to the frontend.
    pub body: ReadBody,
}

/// The API can render its own document or project the station's authorized observation.
#[derive(Clone, Serialize, Deserialize)]
pub enum ReadBody {
    /// The public projection after station redaction and policy checks.
    Resource(serde_json::Value),
    /// Render the root links using only the admitted caller's public capabilities.
    Root(Option<RootAccess>),
    /// Generate from the selected inventory in the frontend.
    OpenApi,
    /// Render the authorized ledger keys using the station-selected mount.
    Operations(OperationIndex),
    /// Render the public receipt for exactly one requested identity.
    Operation(OperationView),
    /// Present the selected status without attaching a configuration validator.
    Status(StatusRead),
}

/// The station checks the authenticated reader and owns the cursor lifetime.
#[derive(Clone, Serialize, Deserialize)]
pub enum StatusRead {
    /// One immutable page of authorized observations.
    Page(Box<StatusPage>),
    /// Canonical selector for restarting an expired snapshot.
    Expired(String),
    /// Canonical selector for a stream GET without a WebSocket upgrade.
    Upgrade(String),
}

/// One cut of the station clock and selected records. No connection or account data.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusPage {
    /// Normalized query without paging parameters.
    pub selector: String,
    /// Opaque identifier of the original capture.
    pub id: uuid::Uuid,
    /// Station invocation that captured the records.
    pub boot: uuid::Uuid,
    /// Confirmed configuration at capture time.
    pub active_revision: Option<String>,
    /// UTC observation stamp when available.
    pub utc: Option<String>,
    /// Station-local time in milliseconds.
    pub monotonic_ms: u64,
    /// Last included state change.
    pub cursor: u64,
    /// Public scope, topic and port choices.
    pub selection: serde_json::Value,
    /// Zero-based position in the capture.
    pub index: usize,
    /// True on the final page.
    pub complete: bool,
    /// Selected public records within the page limit.
    pub status: serde_json::Value,
}

/// A station-approved list of request identities, in ledger order.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationIndex {
    /// The only station boot accepting new requests.
    pub boot: uuid::Uuid,
    /// Retained boot and request IDs, including historical results.
    pub items: Vec<(uuid::Uuid, uuid::Uuid)>,
}

/// Public result for one target. The private operands never cross this channel.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationOutcome {
    /// Station resource the request addressed.
    pub target: uuid::Uuid,
    /// Admitted or rejected target outcome.
    pub outcome: String,
    /// Optional result of a completed public query.
    pub result: Option<serde_json::Value>,
}

/// An authorized receipt projection. The station keeps all write and retry state.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationView {
    /// Boot at admission, including a previous station boot.
    pub boot: uuid::Uuid,
    /// Client-generated request identity.
    pub request: uuid::Uuid,
    /// Redacted request body.
    pub configuration: serde_json::Value,
    /// Current request version used by conditional edits.
    pub version: uuid::Uuid,
    /// Current phase name.
    pub state: String,
    /// Stable ordering from the durable ledger.
    pub outcomes: Vec<OperationOutcome>,
}

/// Visibility established by station authorization for one browser request.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootAccess {
    /// The publicly advertised capability list.
    pub permissions: serde_json::Value,
    /// Whether account administration links are visible.
    pub accounts: bool,
    /// Whether the caller can commission the station.
    pub commissioning: bool,
}

impl PublicRead {
    /// Mark a reply for private transfer. The marker is never accepted from HTTP headers.
    pub fn into_response(self) -> Response<Vec<u8>> {
        let mut response = empty(StatusCode::BAD_GATEWAY);
        response.extensions_mut().insert(self);
        response
    }
}

/// Run only after the station has admitted the precise request target.
pub type Presenter = fn(PathAndQuery, PublicRead) -> Result<Response<Vec<u8>>, StatusCode>;

impl From<Response<Vec<u8>>> for Delivery {
    fn from(mut response: Response<Vec<u8>>) -> Self {
        match response.extensions_mut().remove::<PublicRead>() {
            Some(read) => Self::Read(read),
            None => Self::Http(response.into()),
        }
    }
}

async fn render(
    presenter: Presenter,
    target: PathAndQuery,
    read: PublicRead,
) -> io::Result<Response<Vec<u8>>> {
    // Never run the document generator on the TLS reactor. Retain the slot
    // until CPU work actually exits, including when the client disappears.
    static RENDERS: Semaphore = Semaphore::const_new(4);
    let slot = RENDERS
        .try_acquire()
        .map_err(|_| io::ErrorKind::WouldBlock)?;
    let response = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        presenter(target, read).unwrap_or_else(empty)
    })
    .await
    .map_err(io::Error::other)?;
    if response.body().len() > RESPONSE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(response)
}

/// The station accepts only a UID-verified API peer and rechecks each TLS
/// identity against its own trust snapshot. The TLS private key stays in the API.
#[derive(Clone)]
pub struct StationIngress {
    state: Shared,
    slots: Arc<Semaphore>,
    viewers: Arc<Semaphore>,
    pins: Option<Arc<Mutex<crate::https::profile::PinSource>>>,
}

use crate::https::{Health, ListenerDiagnostics};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    thread,
};

/// Own the API socket only after bind succeeds. Never remove an occupied
/// entry on startup. The systemd installation supplies a protected directory.
struct SocketPath(PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A single cancellable I/O worker for all private API sessions.
pub struct StationListener {
    worker: Option<(oneshot::Sender<()>, thread::JoinHandle<()>)>,
    health: Arc<Health>,
}

impl StationListener {
    /// Consume the same value-free health events as the embedded listener.
    pub fn take_diagnostics(&self) -> ListenerDiagnostics {
        self.health.take()
    }
}

impl Drop for StationListener {
    fn drop(&mut self) {
        let (stop, worker) = self.worker.take().expect("station listener owns worker");
        let _ = stop.send(());
        let _ = worker.join();
    }
}

impl StationIngress {
    /// Start a private station endpoint without ever binding the HTTPS address.
    pub fn bind(
        path: &Path,
        api_uid: u32,
        trust: Arc<ServiceTrust>,
    ) -> io::Result<(StationListener, CoordinatorInbox)> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (listener, bound) = {
            let _entered = runtime.enter();
            let socket = tokio::net::UnixSocket::new_stream()?;
            socket.bind(path)?;
            let bound = SocketPath(path.to_owned());
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
            (socket.listen(CONNECTIONS as u32)?, bound)
        };
        let (service, inbox) = Self::new(trust);
        let (stop, stopped) = oneshot::channel();
        let health = Arc::new(Health::default());
        let network = health.clone();
        let worker = thread::Builder::new()
            .name("rpt-api-inbox".into())
            .spawn(move || {
                let _bound = bound;
                runtime.block_on(service.serve(|| listener.accept(), api_uid, stopped, network));
            })?;
        Ok((
            StationListener {
                worker: Some((stop, worker)),
                health,
            },
            inbox,
        ))
    }

    pub(in crate::https) async fn serve(
        self,
        mut accept: impl AsyncFnMut() -> io::Result<(UnixStream, tokio::net::unix::SocketAddr)>,
        api_uid: u32,
        mut stopped: oneshot::Receiver<()>,
        health: Arc<Health>,
    ) {
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = &mut stopped => break,
                Some(result) = clients.join_next(), if !clients.is_empty() => health.joined(result),
                accepted = accept() => {
                    health.accept_failed(accepted.is_err());
                    let Ok((stream, _)) = accepted else {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        continue;
                    };
                    let service = self.clone();
                    clients.spawn(async move { service.accept(stream, api_uid).await });
                }
            }
        }
        clients.shutdown().await;
    }

    /// Build a bounded inbox for the same serialized station coordinator.
    pub fn new(trust: Arc<ServiceTrust>) -> (Self, CoordinatorInbox) {
        let rotation = trust.rotation.clone();
        let state = Arc::new(Mutex::new(State {
            snapshot: Some(Snapshot {
                config: None,
                trust,
            }),
            pending: VecDeque::new(),
            last_id: 0,
            refresh: Arc::new(Notify::new()),
        }));
        let mut ingress = Self {
            state: state.clone(),
            slots: Arc::new(Semaphore::new(CONNECTIONS)),
            viewers: Arc::new(Semaphore::new(64)),
            pins: None,
        };
        if let Some(pins) = rotation {
            ingress.watch_pins(pins);
        }
        (ingress, CoordinatorInbox(state))
    }

    pub(in crate::https) fn watch_pins(&mut self, pins: crate::https::profile::PinSource) {
        self.pins = Some(Arc::new(Mutex::new(pins)));
    }

    /// Only an authenticated API connection can trigger a read. Serialize it
    /// with publication so an old generation cannot overtake its replacement.
    pub(in crate::https) async fn refresh_pins(&self) -> io::Result<()> {
        let Some(source) = self.pins.clone() else {
            return Ok(());
        };
        let state = self.state.clone();
        tokio::task::spawn_blocking(move || {
            let mut pins = source.lock().expect("station pins");
            if let Some(trust) = pins.changed()? {
                {
                    let mut queue = state.lock().expect("management state");
                    let live = queue.snapshot.as_mut().ok_or(io::ErrorKind::NotConnected)?;
                    live.trust = Arc::new(trust);
                }
                crate::https::refresh_pending(&state);
            }
            Ok(())
        })
        .await?
    }

    /// Serve one API connection. Scope the connection proof and any dependent
    /// maintenance lease to this task even on timeout or cancellation.
    pub async fn accept(&self, socket: UnixStream, api_uid: u32) {
        let Ok(slot) = self.slots.try_acquire() else {
            return;
        };
        let _ = self.session(socket, api_uid, slot).await;
    }

    async fn session(
        &self,
        socket: UnixStream,
        api_uid: u32,
        slot: tokio::sync::SemaphorePermit<'_>,
    ) -> io::Result<()> {
        let (mut link, chain) = timeout(HANDSHAKE_TIME, async {
            let mut link = Link::negotiate(socket, api_uid).await?;
            self.refresh_pins().await?;
            let hello: Certificates = serde_json::from_slice(&link.receive_bytes().await?)?;
            let chain: Chain = hello
                .chain
                .into_iter()
                .map(|cert| {
                    STANDARD
                        .decode(cert)
                        .map(crate::https::CertificateDer::from)
                        .map_err(|_| io::ErrorKind::InvalidData)
                })
                .collect::<Result<Vec<_>, _>>()?
                .into();
            Ok::<_, io::Error>((link, chain))
        })
        .await??;
        let owner = ConnectionOwner(ConnectionProof(Arc::new(true.into())));
        loop {
            let request = timeout(CONNECTION_TIME, link.receive_bytes()).await??;
            let call: Call = serde_json::from_slice(&request)?;
            drop(request);
            let input = call.admit().map_err(|_| io::ErrorKind::InvalidData)?;
            let trust = self
                .state
                .lock()
                .expect("management state")
                .trust()
                .ok_or(io::ErrorKind::NotConnected)?;
            let actor = trust
                .identify(&chain, rustls::pki_types::UnixTime::now())
                .ok_or(io::ErrorKind::PermissionDenied)?;
            let reply = tokio::select! {
                biased;
                _ = link.interrupted() => return Ok(()),
                reply = dispatch(self.state.clone(), chain.clone(), (actor, owner.0.clone()), input) => reply
            };
            match reply {
                CoordinatorReply::Http(response) => {
                    timeout(ADMISSION, link.send(&Delivery::from(response))).await??;
                }
                CoordinatorReply::Status(stream) => {
                    // A long-lived stream has a separate bound. Return request
                    // capacity before acknowledging the upgrade.
                    let _viewer = self
                        .viewers
                        .try_acquire()
                        .map_err(|_| io::ErrorKind::WouldBlock)?;
                    drop(slot);
                    timeout(ADMISSION, link.send(&Delivery::Status)).await??;
                    return status::publish(stream, link).await;
                }
            }
        }
    }
}

/// One connection per authenticated HTTP/1 session. Never replay a call on a
/// replacement socket. A subsequent client must resolve its durable request ID.
pub(in crate::https) struct Peer(Link);

impl Peer {
    pub(in crate::https) fn subscribe(self) -> status::Feed {
        status::Feed::remote(self.0)
    }

    pub(in crate::https) async fn connect(
        socket: UnixStream,
        uid: u32,
        chain: &Chain,
    ) -> io::Result<Self> {
        let mut link = Link::connect(socket, uid, None).await?;
        link.send(&Certificates {
            chain: chain.iter().map(|cert| STANDARD.encode(cert)).collect(),
        })
        .await?;
        Ok(Self(link))
    }

    pub(in crate::https) async fn call(
        &mut self,
        mut input: HttpInput,
        presenter: Option<Presenter>,
    ) -> io::Result<CoordinatorReply<()>> {
        let upgrade = input.status_upgrade;
        let selected = presenter
            .filter(|_| input.method == Method::GET && !upgrade)
            .map(|render| (render, input.target.clone()));
        input.projection = selected.is_some();
        timeout(ADMISSION, self.0.send(&Call::from(input))).await??;
        let bytes = timeout(ADMISSION + REPLY, self.0.receive_bytes()).await??;
        match serde_json::from_slice::<Delivery>(&bytes)? {
            Delivery::Http(reply) => Ok(CoordinatorReply::Http(
                reply.restore().map_err(|_| io::ErrorKind::InvalidData)?,
            )),
            Delivery::Read(read) => {
                let (presenter, target) = selected.ok_or(io::ErrorKind::InvalidData)?;
                Ok(CoordinatorReply::Http(
                    render(presenter, target, read).await?,
                ))
            }
            Delivery::Status if upgrade => Ok(CoordinatorReply::Status(())),
            Delivery::Status => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

#[cfg(test)]
mod tests;

//! Bound HTTP/1 framing, TLS connection tasks and credential-bearing body ownership.
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{self, HeaderName, HeaderValue};
use hyper::http::uri::{Authority, PathAndQuery};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{HeaderMap, Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;
use zeroize::Zeroizing;

use super::{
    BrowserPrincipal, CONNECTIONS, Chain, CoordinatorReply, HANDSHAKES, HttpInput, RequestBody,
    ServiceId, ServiceTrust, Shared, TransportError, dispatch, status,
};

mod compression;
pub(super) mod relay;
pub use compression::canonical_validator;

const HEADERS: usize = 64;
const HEADER_BYTES: usize = 16 * 1024;
const TARGET_BYTES: usize = 2048;
const BODY_BYTES: usize = 1024 * 1024;
const ANNOUNCEMENT_BODY_BYTES: usize = 6 * BODY_BYTES;
pub(super) const RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const HANDSHAKE_TIME: Duration = Duration::from_secs(3);
const HEADER_TIME: Duration = Duration::from_secs(8);
const BODY_TIME: Duration = Duration::from_secs(5);
const ANNOUNCEMENT_BODY_TIME: Duration = Duration::from_secs(30);
const CONNECTION_TIME: Duration = Duration::from_secs(120);
const SHUTDOWN_TIME: Duration = Duration::from_secs(3);

/// Trusted backend authorities and browser origins from host provisioning.
pub struct OriginPolicy {
    hosts: Vec<Authority>,
    origins: Vec<HeaderValue>,
    station: Option<(std::path::PathBuf, u32)>,
    presenter: Option<relay::Presenter>,
}
impl OriginPolicy {
    /// Configure exact authorities and origins. An absent Origin is valid for a direct CLI.
    pub fn new(hosts: Vec<String>, origins: Vec<String>) -> Result<Self, TransportError> {
        let hosts = hosts
            .into_iter()
            .map(|host| {
                if host.contains('@') {
                    return Err(TransportError::Policy);
                }
                host.parse::<Authority>()
                    .map_err(|_| TransportError::Policy)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if hosts.is_empty() {
            return Err(TransportError::Policy);
        }
        let origins = origins
            .into_iter()
            .map(|origin| {
                let uri = origin.parse::<Uri>().map_err(|_| TransportError::Policy)?;
                let authority = uri.authority().ok_or(TransportError::Policy)?;
                let scheme = uri.scheme_str().ok_or(TransportError::Policy)?;
                if !matches!(scheme, "http" | "https")
                    || authority.as_str().contains('@')
                    || origin != format!("{scheme}://{authority}")
                {
                    return Err(TransportError::Policy);
                }
                HeaderValue::from_str(&origin).map_err(|_| TransportError::Policy)
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            hosts,
            origins,
            station: None,
            presenter: None,
        })
    }

    /// Route admitted operations to a UID-verified station. There is no
    /// local fallback if the station is unavailable or a reply is lost.
    pub fn with_station(mut self, path: std::path::PathBuf, uid: u32) -> Self {
        self.station = Some((path, uid));
        self
    }

    /// Render public representations only after successful station authorization.
    pub fn with_presenter(mut self, presenter: relay::Presenter) -> Self {
        self.presenter = Some(presenter);
        self
    }

    fn check(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        let host = single(headers, header::HOST)?.ok_or(StatusCode::BAD_REQUEST)?;
        if !self.hosts.iter().any(|allowed| {
            host.as_bytes()
                .eq_ignore_ascii_case(allowed.as_str().as_bytes())
        }) {
            return Err(StatusCode::FORBIDDEN);
        }
        if single(headers, header::ORIGIN)?.is_some_and(|origin| !self.origins.contains(origin)) {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }
}

pub(super) fn single(
    headers: &HeaderMap,
    name: HeaderName,
) -> Result<Option<&HeaderValue>, StatusCode> {
    let mut values = headers.get_all(name).iter();
    let value = values.next();
    if values.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(value)
}

const BROWSER_ISSUER: HeaderName = HeaderName::from_static("x-rpt-advanced-oidc-issuer");
const BROWSER_SUBJECT: HeaderName = HeaderName::from_static("x-rpt-advanced-oidc-subject");
const BROWSER_USERNAME: HeaderName = HeaderName::from_static("x-rpt-advanced-linux-username");

fn api_credential(
    headers: &HeaderMap,
    trust: &ServiceTrust,
    chain: &Chain,
) -> Result<Option<zeroize::Zeroizing<String>>, StatusCode> {
    let Some(value) = single(headers, header::AUTHORIZATION)? else {
        return Ok(None);
    };
    if !trust.allows_browser_principal(chain) {
        return Err(StatusCode::FORBIDDEN);
    }
    let key = value
        .to_str()
        .ok()
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|key| {
            key.starts_with("rptadv_")
                && key.len() <= 128
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
        .ok_or(StatusCode::UNAUTHORIZED)?;
    Ok(Some(zeroize::Zeroizing::new(key.to_owned())))
}

/// Extract the proxy-derived OIDC issuer and subject without forwarding request headers.
fn browser_principal(
    headers: &HeaderMap,
    trust: &ServiceTrust,
    chain: &Chain,
) -> Result<Option<BrowserPrincipal>, StatusCode> {
    if !headers.contains_key(&BROWSER_ISSUER)
        && !headers.contains_key(&BROWSER_SUBJECT)
        && !headers.contains_key(&BROWSER_USERNAME)
    {
        return Ok(None);
    }
    if !trust.allows_browser_principal(chain) {
        return Err(StatusCode::FORBIDDEN);
    }
    let required = |name| {
        single(headers, name)?
            .and_then(|value| value.to_str().ok())
            .ok_or(StatusCode::BAD_REQUEST)
    };
    let issuer = required(BROWSER_ISSUER)?;
    let subject = required(BROWSER_SUBJECT)?;
    if issuer.len() > TARGET_BYTES
        || issuer.contains('#')
        || subject.is_empty()
        || subject.len() > 255
        || !subject.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let uri = issuer.parse::<Uri>().map_err(|_| StatusCode::BAD_REQUEST)?;
    if uri.scheme_str() != Some("https")
        || uri
            .authority()
            .is_none_or(|authority| authority.as_str().contains('@'))
        || uri.query().is_some()
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(Some(BrowserPrincipal {
        issuer: issuer.to_owned(),
        subject: subject.to_owned(),
        username: single(headers, BROWSER_USERNAME)?
            .map(|value| {
                value
                    .to_str()
                    .map(str::to_owned)
                    .map_err(|_| StatusCode::BAD_REQUEST)
            })
            .transpose()?,
    }))
}

pub(super) fn empty(status: StatusCode) -> Response<Vec<u8>> {
    let mut response = Response::new(Vec::new());
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

fn target(uri: &Uri) -> Result<PathAndQuery, StatusCode> {
    let path = uri
        .path_and_query()
        .ok_or(StatusCode::BAD_REQUEST)?
        .as_str();
    // Authority-form has no path_and_query; absolute-form carries a scheme.
    if uri.scheme().is_some() || !path.starts_with('/') || path.starts_with("//") {
        return Err(StatusCode::BAD_REQUEST);
    }
    if path.len() > TARGET_BYTES {
        return Err(StatusCode::URI_TOO_LONG);
    }
    // Own only the visible canonical path, independently of Hyper's input slab.
    path.parse().map_err(|_| StatusCode::BAD_REQUEST)
}

fn media(method: &Method, headers: &HeaderMap) -> Result<bool, StatusCode> {
    if [
        "x-http-method-override",
        "x-method-override",
        "x-http-method",
    ]
    .iter()
    .any(|key| headers.contains_key(*key))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if single(headers, header::CONTENT_ENCODING)?
        .is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
        || single(headers, header::TRANSFER_ENCODING)?
            .is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"chunked"))
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let expected: &[u8] = match *method {
        Method::POST | Method::PUT => b"application/hal+json",
        Method::PATCH => b"application/json-patch+json",
        _ => return Ok(false),
    };
    if !single(headers, header::CONTENT_TYPE)?
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(expected))
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    Ok(true)
}

const FORWARDED: [HeaderName; 4] = [
    header::ACCEPT,
    header::CONTENT_TYPE,
    header::IF_MATCH,
    header::IF_NONE_MATCH,
];

fn body_limits(
    method: &Method,
    target: &PathAndQuery,
    headers: &HeaderMap,
) -> Result<(usize, Duration), StatusCode> {
    let allowed = media(method, headers)?;
    Ok(if !allowed {
        (0, BODY_TIME)
    } else if method == Method::POST && target.path().ends_with("/voice-messaging/announcements/") {
        // 45 seconds of 48 kHz mono S16LE takes 5,760,000 bytes in base64.
        (ANNOUNCEMENT_BODY_BYTES, ANNOUNCEMENT_BODY_TIME)
    } else {
        (BODY_BYTES, BODY_TIME)
    })
}

async fn read_body(mut input: Incoming, cap: usize) -> Result<RequestBody, StatusCode> {
    let error = if cap != 0 {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        StatusCode::BAD_REQUEST
    };
    if input.size_hint().lower() > cap as u64 {
        return Err(error);
    }
    // Reserve once, including for unknown chunked lengths, to avoid leaving old owned buffers behind.
    let capacity = input
        .size_hint()
        .upper()
        .unwrap_or(cap as u64)
        .min(cap as u64) as usize;
    let mut body = Zeroizing::new(Vec::with_capacity(capacity));
    while let Some(frame) = input.frame().await {
        let data = frame
            .map_err(|_| StatusCode::BAD_REQUEST)?
            .into_data()
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        if data.len() > cap - body.len() {
            return Err(error);
        }
        body.extend_from_slice(&data);
    }
    Ok(RequestBody(body))
}

struct Upgrade {
    compressed: bool,
    offer: hyper::upgrade::OnUpgrade,
    actor: ServiceId,
    stream: status::Feed,
}

pub(super) struct Connection {
    state: Shared,
    policy: Arc<OriginPolicy>,
    chain: Chain,
    proof: super::ConnectionProof,
    upgrade: Mutex<Option<Upgrade>>,
    station: tokio::sync::Mutex<Option<relay::Peer>>,
}

impl Connection {
    // The connection proof stays live exactly while the authenticated HTTP task owns it.
    pub(super) async fn while_authenticated(
        chain: Option<Chain>,
        state: Shared,
        policy: Arc<OriginPolicy>,
        serve: impl AsyncFnOnce(Arc<Self>),
    ) {
        let Some(chain) = chain else { return };
        let owner = super::ConnectionOwner(super::ConnectionProof(Arc::new(true.into())));
        let connection = Arc::new(Self {
            state,
            policy,
            chain,
            proof: owner.0.clone(),
            upgrade: Mutex::new(None),
            station: tokio::sync::Mutex::new(None),
        });
        serve(connection).await;
    }

    async fn handle(
        &self,
        mut request: Request<Incoming>,
    ) -> Result<Response<Full<Bytes>>, StatusCode> {
        let trust = self
            .state
            .lock()
            .expect("management state")
            .trust()
            .ok_or(StatusCode::FORBIDDEN)?;
        let actor = trust
            .identify(&self.chain, rustls::pki_types::UnixTime::now())
            .ok_or(StatusCode::FORBIDDEN)?;
        let target = target(request.uri())?;
        self.policy.check(request.headers())?;
        let api_credential = api_credential(request.headers(), &trust, &self.chain)?;
        let browser_principal = if api_credential.is_some() {
            // Older backends reject this marker as an invalid OIDC assertion. Keep the
            // machine ingress closed if the proxy and controller are upgraded separately.
            if single(request.headers(), BROWSER_ISSUER)?
                .is_none_or(|value| value != "rptadv-machine-key")
                || request.headers().contains_key(&BROWSER_SUBJECT)
                || request.headers().contains_key(&BROWSER_USERNAME)
            {
                return Err(StatusCode::BAD_REQUEST);
            }
            None
        } else {
            browser_principal(request.headers(), &trust, &self.chain)?
        };
        let (body_cap, body_time) = body_limits(request.method(), &target, request.headers())?;
        let gzip = compression::accepts_gzip(request.headers());
        let upgrade = status::accept_key(
            target.path(),
            request.method(),
            request.version(),
            request.headers(),
        )?
        .map(|key| (key, hyper::upgrade::on(&mut request)));
        let (parts, body) = request.into_parts();
        let mut headers = HeaderMap::new();
        for name in FORWARDED {
            for value in parts.headers.get_all(&name) {
                let value = if name == header::IF_MATCH || name == header::IF_NONE_MATCH {
                    compression::canonical_validators(value)
                } else {
                    value.clone()
                };
                headers.append(name.clone(), value);
            }
        }
        let body = timeout(body_time, read_body(body, body_cap))
            .await
            .map_err(|_| StatusCode::REQUEST_TIMEOUT)??;
        let input = HttpInput {
            method: parts.method,
            target,
            headers,
            body,
            browser_principal,
            api_credential,
            status_upgrade: upgrade.is_some(),
            projection: false,
        };
        let reply = if let Some((path, uid)) = &self.policy.station {
            self.forward(path, *uid, input).await?
        } else {
            match dispatch(
                self.state.clone(),
                self.chain.clone(),
                (actor.clone(), self.proof.clone()),
                input,
            )
            .await
            {
                CoordinatorReply::Http(response) => CoordinatorReply::Http(response),
                CoordinatorReply::Status(stream) => {
                    CoordinatorReply::Status(status::Feed::from(stream))
                }
            }
        };
        match reply {
            CoordinatorReply::Http(reply) => Ok(encode(compression::apply(reply, gzip))),
            CoordinatorReply::Status(stream) => {
                let (key, offer) = upgrade.ok_or(StatusCode::BAD_REQUEST)?;
                if !self.authorized(&actor) {
                    return Err(StatusCode::FORBIDDEN);
                }
                *self.upgrade.lock().expect("upgraded connection") = Some(Upgrade {
                    offer,
                    actor,
                    stream,
                    compressed: key.compression.is_some(),
                });
                Ok(status::switch(key))
            }
        }
    }

    async fn forward(
        &self,
        path: &std::path::Path,
        uid: u32,
        input: HttpInput,
    ) -> Result<CoordinatorReply<status::Feed>, StatusCode> {
        let mut slot = self.station.lock().await;
        // Own the socket while an exchange is outstanding. Cancellation or a
        // partial reply discards it rather than presenting a stale response.
        let mut peer = match slot.take() {
            Some(peer) => peer,
            None => timeout(HANDSHAKE_TIME, async {
                let stream = tokio::net::UnixStream::connect(path).await?;
                relay::Peer::connect(stream, uid, &self.chain).await
            })
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        };
        match peer
            .call(input, self.policy.presenter)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?
        {
            CoordinatorReply::Http(response) => {
                *slot = Some(peer);
                Ok(CoordinatorReply::Http(response))
            }
            CoordinatorReply::Status(()) => Ok(CoordinatorReply::Status(peer.subscribe())),
        }
    }

    fn stream_authorization<'a>(
        &'a self,
        actor: &'a ServiceId,
    ) -> impl FnMut() -> status::Authorization + 'a {
        use status::Authorization;

        let mut verified = None;
        move || {
            let Some(trust) = self.state.lock().expect("management state").trust() else {
                // Closing the listener or its coordinator withdraws the snapshot
                // before the stream observes the listener's stop signal.
                return Authorization::Stopped;
            };
            let now = rustls::pki_types::UnixTime::now();
            if verified
                .as_ref()
                .is_some_and(|(previous, second)| Arc::ptr_eq(previous, &trust) && *second == now)
            {
                return Authorization::Allowed;
            }
            if trust.identify(&self.chain, now).as_ref() != Some(actor) {
                return Authorization::Denied;
            }
            verified = Some((trust, now));
            Authorization::Allowed
        }
    }

    fn authorized(&self, actor: &ServiceId) -> bool {
        let trust = self.state.lock().expect("management state").trust();
        trust
            .and_then(|trust| trust.identify(&self.chain, rustls::pki_types::UnixTime::now()))
            .as_ref()
            == Some(actor)
    }
}

pub(super) fn encode(response: Response<Vec<u8>>) -> Response<Full<Bytes>> {
    let (parts, body) = response.into_parts();
    // The HTTP/1 owner supplies the version, canonical reason and framing.
    let mut wire = Response::new(Full::new(Bytes::from(body)));
    *wire.status_mut() = parts.status;
    *wire.headers_mut() = parts.headers;
    let advertise_upgrade = wire.status() == StatusCode::UPGRADE_REQUIRED
        && wire
            .headers()
            .get(header::UPGRADE)
            .is_some_and(|h| h == "websocket");
    let headers = wire.headers_mut();
    for name in [
        header::CONTENT_LENGTH,
        header::TRANSFER_ENCODING,
        header::TRAILER,
        header::UPGRADE,
    ] {
        headers.remove(name);
    }
    if advertise_upgrade {
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    }
    let close = headers
        .get_all(header::CONNECTION)
        .iter()
        .any(|v| v.as_bytes().eq_ignore_ascii_case(b"close"));
    headers.remove(header::CONNECTION);
    let connection = match (advertise_upgrade, close) {
        (true, true) => Some("Upgrade, close"),
        (true, false) => Some("Upgrade"),
        (false, true) => Some("close"),
        (false, false) => None,
    };
    if let Some(connection) = connection {
        headers.insert(header::CONNECTION, HeaderValue::from_static(connection));
    }
    let cache = if compression::no_transform(headers) {
        "no-store, no-transform"
    } else {
        "no-store"
    };
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    // Reserve space for the canonical status line, Date, framing, a generated
    // connection header and the final CRLF, including for HTTP/1.0 clients.
    if headers.len() > HEADERS - 3
        || headers
            .iter()
            .map(|(n, v)| n.as_str().len() + v.len() + 4)
            .sum::<usize>()
            > HEADER_BYTES - 160
        || wire.body().size_hint().lower() > RESPONSE_BYTES as u64
    {
        let mut error = Response::new(Full::new(Bytes::new()));
        *error.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        error
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        error
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
        return error;
    }
    wire
}

pub(super) async fn serve(
    mut accept: impl AsyncFnMut() -> std::io::Result<(TcpStream, std::net::SocketAddr)>,
    state: Shared,
    policy: OriginPolicy,
    mut stop: oneshot::Receiver<()>,
    health: Arc<super::Health>,
) {
    let refresh = state.lock().expect("management state").refresh.clone();
    let mut clients = JoinSet::new();
    let policy = Arc::new(policy);
    let handshakes = Arc::new(Semaphore::new(HANDSHAKES));
    let http_slots = Arc::new(Semaphore::new(CONNECTIONS));
    let (stopping, _) = watch::channel(false);
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => break,
            _ = refresh.notified() => super::refresh_pending(&state),
            Some(result) = clients.join_next(), if !clients.is_empty() => health.joined(result),
            accepted = accept() => {
                health.accept_failed(accepted.is_err());
                let Ok((socket, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                };
                let Ok(http_slot) = http_slots.clone().try_acquire_owned() else { continue; };
                let Ok(permit) = handshakes.clone().try_acquire_owned() else { continue; };
                let config = state.lock().expect("management state").snapshot.as_ref().and_then(|s| s.config.clone());
                let Some(config) = config else { break; };
                let state = state.clone();
                let policy = policy.clone();
                let mut shutdown = stopping.subscribe();
                clients.spawn(async move {
                    let tls = timeout(HANDSHAKE_TIME, TlsAcceptor::from(config).accept(socket)).await;
                    drop(permit);
                    let Ok(Ok(stream)) = tls else { return; };
                    let peer = stream.get_ref().1.peer_certificates().map(Arc::from);
                    Connection::while_authenticated(peer, state, policy, async move |connection| {
                        let http_connection = connection.clone();
                        let service = service_fn(move |req| {
                            let http_connection = http_connection.clone();
                            async move {
                                Ok::<_, Infallible>(http_connection.handle(req).await
                                    .unwrap_or_else(|fault| encode(empty(fault))))
                            }
                        });
                        let mut http = http1::Builder::new();
                        http.timer(TokioTimer::new()).header_read_timeout(HEADER_TIME)
                            .max_headers(HEADERS).max_header_size(HEADER_BYTES).max_buf_size(HEADER_BYTES);
                        let run = http.serve_connection(TokioIo::new(stream), service).with_upgrades();
                        tokio::select! {
                            _ = shutdown.wait_for(|stopping| *stopping) => return,
                            _ = timeout(CONNECTION_TIME, run) => {}
                        }
                        let upgrade = connection.upgrade.lock().expect("upgraded connection").take();
                        if let Some(Upgrade { offer, actor, stream, compressed }) = upgrade {
                            // Return HTTP capacity at upgrade; the same task remains owned by
                            // the listener's JoinSet with the TLS proof through stream shutdown.
                            drop(http_slot);
                            status::run(offer, stream, compressed, connection.stream_authorization(&actor), shutdown).await;
                        }
                    }).await;
                });
            }
        }
    }
    stopping.send_replace(true);
    drain_clients(clients, &health, SHUTDOWN_TIME).await;
}

pub(super) async fn drain_clients(
    mut clients: JoinSet<()>,
    health: &super::Health,
    grace: Duration,
) {
    if timeout(grace, async {
        while let Some(result) = clients.join_next().await {
            health.joined(result);
        }
    })
    .await
    .is_err()
    {
        clients.shutdown().await;
    }
}

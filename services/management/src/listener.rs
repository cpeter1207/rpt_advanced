//! Dedicated proxy mTLS on loopback. One bounded HTTP/1.1 message per connection.
use crate::{
    Result,
    api::{Call, Identity, Ledger, ROOT, Reply, Request, Services},
    worker,
};
use rustls::{
    RootCertStore, ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivateKeyDer},
    server::WebPkiClientVerifier,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::net::UnixStream,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

mod decode;
#[cfg(test)]
mod tests;

const ACCOUNTS: &str = "/run/rpt-advanced-accounts/management.sock";
const DOWN: &str = "unavailable";
const BAD: &str = "bad_request";

const DEFAULT_IO: Duration = Duration::from_secs(6);
const POLICY_READ: Duration = Duration::from_secs(30);

// A local uncached APT scan on Pi 3 can take longer than the general
// worker deadline. Keep three accept loops available to other operations.
static PACKAGE_SCAN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn read_budget(call: &Call) -> Duration {
    if matches!(call, Call::Network { .. }) {
        Duration::from_secs(45)
    } else if matches!(call, Call::Packages) {
        POLICY_READ
    } else {
        DEFAULT_IO
    }
}

fn exchange(
    mut stream: UnixStream,
    payload: Value,
    max: usize,
    read_wait: Duration,
) -> Result<Value> {
    stream.set_read_timeout(Some(read_wait)).map_err(|_| DOWN)?;
    stream
        .set_write_timeout(Some(DEFAULT_IO))
        .map_err(|_| DOWN)?;
    stream
        .write_all(payload.to_string().as_bytes())
        .map_err(|_| DOWN)?;
    stream.shutdown(Shutdown::Write).map_err(|_| DOWN)?;
    let mut bytes = Vec::new();
    stream
        .take((max + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| DOWN)?;
    if bytes.len() > max {
        return Err(DOWN);
    }
    serde_json::from_slice(&bytes).map_err(|_| DOWN)
}

fn authorize(stream: UnixStream, identity: &Identity) -> Result<Uuid> {
    let reply = exchange(
        stream,
        json!({"op":"authorize","issuer":identity.issuer,
        "subject":identity.subject,"principal":identity.principal}),
        4096,
        DEFAULT_IO,
    )?;
    if reply["error"] == "unavailable" {
        return Err(DOWN);
    }
    serde_json::from_value(reply["result"]["account_id"].clone()).map_err(|_| "forbidden")
}

struct Local<'a> {
    accounts: &'a str,
    socket: &'a str,
}
const APPLIANCE: Local = Local {
    accounts: ACCOUNTS,
    socket: worker::SOCKET,
};
impl Services for Local<'_> {
    fn authorize(&self, identity: &Identity) -> Result<Uuid> {
        authorize(
            UnixStream::connect(self.accounts).map_err(|_| DOWN)?,
            identity,
        )
    }
    fn query(&self, call: Call) -> Result<Value> {
        self.query_with_gate(call, &PACKAGE_SCAN)
    }
}

impl Local<'_> {
    fn query_with_gate(&self, call: Call, gate: &std::sync::Mutex<()>) -> Result<Value> {
        let _scan = matches!(call, Call::Packages)
            .then(|| gate.try_lock().map_err(|_| "busy"))
            .transpose()?;
        let read_wait = read_budget(&call);
        let response = exchange(
            UnixStream::connect(self.socket).map_err(|_| DOWN)?,
            json!(call),
            16 * 1024 * 1024,
            read_wait,
        )?;
        match response["error"].as_str() {
            Some("busy") => Err("busy"),
            Some("missing") => Err("missing"),
            Some("unknown_receipt") => Ok(json!({"state":"indeterminate"})),
            _ => response.get("result").cloned().ok_or(DOWN),
        }
    }
}

fn read_request(input: &mut impl BufRead) -> Result<(Identity, Request)> {
    let mut head = Vec::new();
    let mut bounded = Read::take(&mut *input, 16384);
    while !head.ends_with(b"\r\n\r\n") {
        if bounded.read_until(b'\n', &mut head).map_err(|_| BAD)? == 0 {
            return Err(BAD);
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut parsed = httparse::Request::new(&mut headers);
    if !parsed.parse(&head).map_err(|_| BAD)?.is_complete() {
        return Err(BAD);
    }
    let mut fields = std::collections::BTreeMap::new();
    for header in parsed.headers.iter() {
        let key = header.name.to_ascii_lowercase();
        if matches!(
            key.as_str(),
            "authorization" | "transfer-encoding" | "content-encoding"
        ) || fields
            .insert(key, std::str::from_utf8(header.value).map_err(|_| BAD)?)
            .is_some()
        {
            return Err(BAD);
        }
    }
    let get = |name: &str| fields.get(name).copied().unwrap_or_default();
    let identity = Identity {
        issuer: get("x-rpt-advanced-oidc-issuer").into(),
        subject: get("x-rpt-advanced-oidc-subject").into(),
        principal: get("x-rpt-advanced-linux-username").into(),
    };
    let method = parsed.method.ok_or(BAD)?;
    let path = parsed
        .path
        .and_then(|p| p.strip_prefix(ROOT))
        .ok_or("missing")?;
    let length = fields
        .get("content-length")
        .map_or(Ok(0), |v| v.parse::<usize>().map_err(|_| BAD))?;
    if length > 65536 {
        return Err("too_large");
    }
    let mut request = Request::get(path);
    request.method = method.into();
    request.etag = fields.get("if-match").map(|s| (*s).to_owned());
    request.create = get("if-none-match") == "*";
    if request.create && request.etag.is_some() {
        return Err(BAD);
    }
    match (method, get("content-type")) {
        ("GET", _) if length == 0 => (),
        ("GET", _) => return Err(BAD),
        ("PUT", "application/hal+json") | ("PATCH", "application/json-patch+json") => {
            let mut bytes = vec![0u8; length];
            input.read_exact(&mut bytes).map_err(|_| BAD)?;
            request.body = decode::decode_value(&bytes).map_err(|_| BAD)?;
        }
        ("PUT" | "PATCH", _) => return Err("media"),
        _ => return Err("method"),
    }
    Ok((identity, request))
}

fn write_reply(mut out: impl Write, reply: Reply, openapi: bool) -> std::io::Result<()> {
    let body = reply.body.to_string();
    let media = if openapi {
        "application/vnd.oai.openapi+json;version=3.1"
    } else {
        "application/hal+json; profile=\"/api/v1/management/openapi.json\""
    };
    write!(
        out,
        "HTTP/1.1 {} Response\r\nContent-Type: {media}\r\nCache-Control: no-store\r\nConnection: close\r\nETag: {}\r\nContent-Length: {}\r\n\r\n{body}",
        reply.status,
        reply.etag(),
        body.len()
    )?;
    out.flush()
}

/// Mutating requests and timer events serialize on the stable lock, while
/// independent reads observe the last completely published ledger.
fn transaction<T>(
    root: &Path,
    write: bool,
    apply: impl FnOnce(&mut Ledger) -> Result<T>,
) -> Result<T> {
    let _lease = write.then(|| worker::lock(root)).transpose()?;
    let state = root.join("ledger.json");
    let original = if state.try_exists().map_err(|_| "storage")? {
        Some(crate::load(&state)?)
    } else {
        None
    };
    let mut ledger = original
        .clone()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| "storage")?
        .unwrap_or_default();
    let response = apply(&mut ledger)?;
    if write {
        let serialized = json!(ledger);
        if original.as_ref() != Some(&serialized) {
            crate::save(&state, &serialized)?;
        }
    }
    Ok(response)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Scheduled work is committed first. Worker dispatch is a separate transaction.
pub fn timer(root: &Path) -> Result<()> {
    let poll = || {
        transaction(root, true, |ledger| ledger.dispatch(&APPLIANCE))?;
        transaction(root, true, |ledger| {
            let timestamp = now();
            ledger.tick(timestamp)?;
            ledger.refresh_if_due(timestamp);
            Ok(())
        })?;
        transaction(root, true, |ledger| ledger.dispatch(&APPLIANCE))
    };
    // A concurrent edit or worker owns the lease. The next timer poll
    // resumes the same durable intent without marking this unit failed.
    match poll() {
        Err("busy") => Ok(()),
        result => result,
    }
}

struct Endpoint {
    config: Arc<ServerConfig>,
    proxy: CertificateDer<'static>,
}

fn credential(root: &Path, name: &str) -> Result<Vec<u8>> {
    fs::read(root.join(format!("rpt-advanced.management.{name}"))).map_err(|_| "credentials")
}
impl Endpoint {
    fn load(root: &Path) -> Result<Self> {
        let mut ca = RootCertStore::empty();
        ca.add(credential(root, "client-ca")?.into())
            .map_err(|_| "credentials")?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verify = WebPkiClientVerifier::builder_with_provider(Arc::new(ca), provider.clone())
            .build()
            .map_err(|_| "credentials")?;
        let key =
            PrivateKeyDer::try_from(credential(root, "server-key")?).map_err(|_| "credentials")?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| "credentials")?
            .with_client_cert_verifier(verify)
            .with_single_cert(vec![credential(root, "server-cert")?.into()], key)
            .map_err(|_| "credentials")?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            config: Arc::new(config),
            proxy: credential(root, "proxy-cert")?.into(),
        })
    }
    fn connection(&self, mut stream: TcpStream, root: &Path, host: &impl Services) -> Result<()> {
        let limit = Some(Duration::from_secs(5));
        stream.set_read_timeout(limit).map_err(|_| DOWN)?;
        stream.set_write_timeout(limit).map_err(|_| DOWN)?;
        let mut tls = ServerConnection::new(self.config.clone()).map_err(|_| DOWN)?;
        tls.complete_io(&mut stream).map_err(|_| "forbidden")?;
        if tls.peer_certificates().and_then(|chain| chain.first()) != Some(&self.proxy) {
            return Err("forbidden");
        }
        let mut stream = StreamOwned::new(tls, stream);
        let mut schema = false;
        let reply = read_request(&mut BufReader::new(&mut stream))
            .and_then(|(actor, req)| {
                schema = req.path == "openapi.json";
                transaction(root, req.method != "GET", |book| {
                    book.handle(host, &actor, &req, now())
                })
            })
            .unwrap_or_else(Reply::error);
        write_reply(&mut stream, reply, schema).map_err(|_| DOWN)
    }
}

/// Four independent accept loops bound simultaneous handshakes and parser memory.
pub fn serve(root: &Path, credentials: &Path, port: u16) -> Result<()> {
    let endpoint = Endpoint::load(credentials)?;
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|_| DOWN)?;
    serve_on(listener, root, endpoint, &APPLIANCE)
}

/// A timer dispatch may already own the ledger when systemd starts HTTPS.
/// Wait only during startup. Concurrent API writes still get an immediate conflict.
fn begin_invocation(root: &Path, mut retries: u8) -> Result<()> {
    loop {
        let result = transaction(root, true, |book| {
            book.rotate();
            Ok(())
        });
        if result != Err("busy") || retries == 0 {
            return result;
        }
        retries -= 1;
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn serve_on(
    listener: TcpListener,
    root: &Path,
    endpoint: Endpoint,
    host: &(impl Services + Sync),
) -> Result<()> {
    // Cover one worker socket timeout without consuming a systemd restart.
    begin_invocation(root, 60)?;
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for stream in listener.incoming().map_while(std::result::Result::ok) {
                    let _ = endpoint.connection(stream, root, host);
                }
            });
        }
    });
    Err(DOWN)
}

//! A fresh API process reconnects to the same station after losing an HTTP reply.
mod pki;
use pki::Pki;
use rptadv_peer_support::https::{
    CoordinatorInbox, PublicRead, ReadBody, Response, RootAccess, ServiceId, ServiceTrust,
    StationIngress, StatusStream,
};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde_json::{Value, json};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::{fs::PermissionsExt, net::UnixDatagram};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::{WebSocket, protocol::Role};

use super::{notify, station_account, supervise};

#[test]
fn readiness_is_local_to_the_tls_listener() {
    use std::os::linux::net::SocketAddrExt;
    let address = std::os::unix::net::SocketAddr::from_abstract_name(
        format!("rpt-api-test-{}", std::process::id()).as_bytes(),
    )
    .unwrap();
    let socket = std::os::unix::net::UnixDatagram::bind_addr(&address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let name = format!("@rpt-api-test-{}", std::process::id());
    notify(std::ffi::OsStr::new(&name), b"READY=1").unwrap();
    let mut data = [0; 64];
    let count = socket.recv(&mut data).unwrap();
    assert_eq!(&data[..count], b"READY=1");
}

impl Pki {
    fn trust(&self, ca: &str, names: &[(&str, &str)]) -> ServiceTrust {
        let pins = names
            .iter()
            .map(|(name, actor)| {
                (
                    ServiceTrust::leaf_pin(&self.cert(name)),
                    ServiceId::new(actor).unwrap(),
                )
            })
            .collect();
        ServiceTrust::new(vec![self.cert(ca)], pins).unwrap()
    }

    fn client(&self, ca: &str, name: Option<&str>) -> Arc<ClientConfig> {
        self.client_versions(ca, name, rustls::DEFAULT_VERSIONS)
    }

    fn client_versions(
        &self,
        ca: &str,
        name: Option<&str>,
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> Arc<ClientConfig> {
        let mut roots = RootCertStore::empty();
        roots.add(self.cert(ca)).unwrap();
        let builder =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(versions)
                .unwrap()
                .with_root_certificates(roots);
        Arc::new(match name {
            Some(name) => builder
                .with_client_auth_cert(vec![self.cert(name)], self.key(name))
                .unwrap(),
            None => builder.with_no_client_auth(),
        })
    }
}

type Client = BufReader<StreamOwned<ClientConnection, TcpStream>>;

fn connect(addr: SocketAddr, config: Arc<ClientConfig>, name: &'static str) -> Client {
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    tcp.set_write_timeout(Some(Duration::from_secs(4))).unwrap();
    let conn = ClientConnection::new(config, ServerName::try_from(name).unwrap()).unwrap();
    BufReader::new(StreamOwned::new(conn, tcp))
}

const GET: &[u8] = b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n";

fn send(client: &mut Client, request: &[u8]) -> io::Result<()> {
    client.get_mut().write_all(request)?;
    client.get_mut().flush()
}

fn status(client: &mut Client) -> io::Result<u16> {
    let mut line = String::new();
    client.read_line(&mut line)?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .ok_or(io::ErrorKind::InvalidData)?;
    loop {
        line.clear();
        if client.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if line == "\r\n" {
            return Ok(status);
        }
    }
}

fn claim(inbox: &mut CoordinatorInbox) -> rptadv_peer_support::https::AdmittedRequest {
    let start = Instant::now();
    loop {
        if let Some(request) = inbox.try_recv() {
            return request;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "no authenticated request admitted"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

type StatusSocket = WebSocket<StreamOwned<ClientConnection, TcpStream>>;

fn send_status(client: &mut Client, host: &str, other: &str) {
    let request = format!(
        "GET /api/v1/status/stream/?port=example HTTP/1.1\r\nHost: {host}\r\n{other}\
         Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: rptadv.status.v1\r\n\r\n"
    );
    send(client, request.as_bytes()).unwrap();
}

fn status_upgrade(client: &mut Client) -> Option<String> {
    let mut line = String::new();
    client.read_line(&mut line).unwrap();
    assert_eq!(line.split_whitespace().nth(1), Some("101"));
    let mut found = false;
    let mut negotiated = false;
    let mut extension = None;
    loop {
        line.clear();
        assert!(client.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("sec-websocket-accept") {
            assert_eq!(value.trim(), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
            found = true;
        }
        if name.eq_ignore_ascii_case("sec-websocket-protocol") {
            assert_eq!(value.trim(), "rptadv.status.v1");
            negotiated = true;
        }
        if name.eq_ignore_ascii_case("sec-websocket-extensions") {
            assert!(extension.replace(value.trim().to_owned()).is_none());
        }
    }
    assert!(found && negotiated);
    extension
}

fn status_socket(mut client: Client) -> StatusSocket {
    assert!(status_upgrade(&mut client).is_none());
    let initial = client.buffer().to_vec();
    WebSocket::from_partially_read(client.into_inner(), initial, Role::Client, None)
}

fn status_frame(client: &mut StatusSocket) -> Value {
    serde_json::from_str(client.read().unwrap().to_text().unwrap()).unwrap()
}

#[test]
fn child_api() {
    let Some(socket) = std::env::var_os("RPT_TEST_CHILD_SOCKET") else {
        return;
    };
    assert!(supervise(socket.into(), rptadv_station_ipc::service_uid()).is_err());
}

#[test]
fn local_listener_failure_stops_watchdog_notifications() {
    use rptadv_peer_support::https::TransportEvent;
    let socket = std::ffi::OsStr::new("@rptadv-notify-unavailable");
    assert!(super::watch(socket, || (false, vec![TransportEvent::AcceptFailed])).is_err());
    assert!(super::watch(socket, || (true, vec![TransportEvent::AcceptRecovered])).is_err());
    if std::env::var_os("RPT_ADVANCED_TEST_STATION_ACCOUNT").is_some() {
        // The disposable quality image supplies a real local identity.
        assert!(rptadv_station_ipc::local_service_uid("rpt-advanced").is_ok());
    }
    assert_eq!(
        super::main(),
        Err("Controller API startup or health check failed")
    );
}

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        self.0.wait().unwrap();
    }
}

#[test]
fn api_restart_preserves_the_station_and_reopens_the_status_feed() {
    let pki = Pki::new();
    let socket = pki.0.join("api.sock");
    let credentials = pki.0.join("api-credentials");
    fs::create_dir(&credentials).unwrap();
    fs::set_permissions(&credentials, fs::Permissions::from_mode(0o700)).unwrap();
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut profile: Value =
        serde_json::from_slice(include_bytes!("../tests/service.json")).unwrap();
    profile["listen"] = json!(address);
    profile["authorities"] = json!(["localhost"]);
    for (id, bytes) in [
        ("client-ca", pki.cert("client").to_vec()),
        ("server-leaf", pki.cert("server").to_vec()),
        ("operator-leaf", pki.cert("cli").to_vec()),
        ("server-key", pki.key("server").secret_der().to_vec()),
        ("api-profile", serde_json::to_vec(&profile).unwrap()),
    ] {
        let path = credentials.join(format!("rpt-advanced.tls.{id}"));
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    }
    let notify = pki.0.join("notify");
    let ready = UnixDatagram::bind(&notify).unwrap();
    ready
        .set_read_timeout(Some(Duration::from_secs(6)))
        .unwrap();
    let launch = || {
        let api = Daemon(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::child_api", "--nocapture"])
                .env("CREDENTIALS_DIRECTORY", &credentials)
                .env("NOTIFY_SOCKET", &notify)
                .env("RPT_TEST_CHILD_SOCKET", &socket)
                .spawn()
                .unwrap(),
        );
        let mut packet = [0; 64];
        let size = ready.recv(&mut packet).unwrap();
        assert_eq!(&packet[..size], b"READY=1");
        api
    };
    let client = || connect(address, pki.client("backend", Some("cli")), "localhost");
    let initial = launch();
    let mut unavailable = client();
    send(&mut unavailable, GET).unwrap();
    assert_eq!(status(&mut unavailable).unwrap(), 503);
    drop(unavailable);
    let trust = Arc::new(pki.trust("client", &[("cli", "operator-cli")]));
    let (_station, mut inbox) =
        StationIngress::bind(&socket, rptadv_station_ipc::service_uid(), trust).unwrap();
    let discover = |inbox: &mut CoordinatorInbox, accounts: bool| {
        let mut remote = client();
        send(
            &mut remote,
            b"GET /api/v1/ HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
        let request = claim(inbox);
        assert!(request.wants_projection());
        request.respond(PublicRead {
            revision: "first".into(),
            inventory: json!({"mount":"/api/v1","access":true,"commissioning":true,
                "voice":false,"webrtc":false,"preview":false,"stream_profile":{"mode":"installed"}}),
            body: ReadBody::Root(Some(RootAccess {
                permissions: json!(["read"]),
                accounts,
                commissioning: !accounts,
            })),
        }.into_response());
        assert_eq!(status(&mut remote).unwrap(), 200);
        let mut payload = Vec::new();
        remote.read_to_end(&mut payload).unwrap();
        let body: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(body["permissions"], json!(["read"]));
        assert_eq!(body["_links"]["rpt:access-users"].is_object(), accounts);
        assert_eq!(body["_links"]["rpt:commissioning"].is_object(), !accounts);
        payload
    };
    let first_discovery = discover(&mut inbox, true);
    assert_ne!(first_discovery, discover(&mut inbox, false));
    let observe = |inbox: &mut CoordinatorInbox| {
        let mut remote = client();
        send_status(&mut remote, "localhost", "");
        let request = claim(inbox);
        assert!(!request.wants_projection());
        let (publisher, stream) = StatusStream::new(
            "same-boot".into(),
            vec![json!({"revision":"original"})],
            None,
        );
        request.respond_status_stream(stream);
        let mut status = status_socket(remote);
        let first = status_frame(&mut status);
        assert_eq!(first["type"], "snapshot");
        assert_eq!(first["boot_id"], "same-boot");
        assert_eq!(first["data"]["revision"], "original");
        (publisher, status)
    };
    let (publisher, _first) = observe(&mut inbox);
    let mut command = client();
    send(&mut command,b"POST /api/v1/operations/ HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/hal+json\r\nContent-Length: 2\r\n\r\n{}").unwrap();
    let operation = claim(&mut inbox);
    assert_eq!(operation.actor.as_str(), "operator-cli");
    assert!(!operation.wants_projection());
    let admitted = operation.connection.clone();
    drop(initial);
    let deadline = Instant::now() + Duration::from_secs(3);
    while publisher.is_open() || admitted.is_alive() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    operation.respond(Response::new(b"lost".to_vec()));
    assert!(inbox.try_recv().is_none());
    let mut replacement = launch();
    let (_publisher, _second) = observe(&mut inbox);
    assert_eq!(first_discovery, discover(&mut inbox, true));
    let mut command = client();
    send(
        &mut command,
        b"GET /api/v1/operations/original/ HTTP/1.1\r\nHost: localhost\r\n\r\n",
    )
    .unwrap();
    let read = claim(&mut inbox);
    assert_eq!(read.method, "GET");
    assert_eq!(read.target.path(), "/api/v1/operations/original/");
    read.respond(Response::builder().status(204).body(Vec::new()).unwrap());
    assert_eq!(status(&mut command).unwrap(), 204);
    let mut spec = client();
    send(
        &mut spec,
        b"GET /api/v1/openapi.json HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .unwrap();
    let request = claim(&mut inbox);
    assert!(request.wants_projection());
    request.respond(
        PublicRead {
            revision: "first".into(),
            inventory: json!({"mount":"/api/v1","access":false,"commissioning":false,
            "voice":false,"webrtc":false,"preview":false,"stream_profile":{"mode":"installed"}}),
            body: ReadBody::OpenApi,
        }
        .into_response(),
    );
    assert_eq!(status(&mut spec).unwrap(), 200);
    let mut payload = Vec::new();
    spec.read_to_end(&mut payload).unwrap();
    let body: Value = serde_json::from_slice(&payload).unwrap();
    assert!(body["paths"]["/health/"]["get"].is_object());
    assert_eq!(body["x-rptadv-status-stream"]["mode"], "installed");
    let mut packet = [0; 64];
    let size = ready.recv(&mut packet).unwrap();
    assert_eq!(&packet[..size], b"WATCHDOG=1");
    fs::remove_file(&notify).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = replacement.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn station_account_allows_only_the_two_exact_local_identities() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    assert_eq!(station_account(None), Ok("rpt-advanced"));
    assert_eq!(
        station_account(Some(OsStr::new("rpt-advanced"))),
        Ok("rpt-advanced")
    );
    assert_eq!(
        station_account(Some(OsStr::new("asterisk"))),
        Ok("asterisk")
    );
    for invalid in [
        b"".as_slice(),
        b"root",
        b"0",
        b"Asterisk",
        b"asterisk ",
        b"\xff",
    ] {
        assert_eq!(station_account(Some(OsStr::from_bytes(invalid))), Err(()));
    }
}

#[test]
fn station_socket_uses_only_the_fixed_default_or_a_protected_station_directory() {
    use std::{ffi::OsStr, os::unix::fs::symlink, path::PathBuf};
    let uid = rptadv_station_ipc::service_uid();
    assert_eq!(
        super::station_socket(None, uid),
        Ok(PathBuf::from(super::STATION))
    );
    for path in [
        "",
        "relative",
        "/",
        "//tmp",
        "/tmp/",
        "/tmp/.",
        "/tmp/../run",
    ] {
        assert!(super::station_socket(Some(OsStr::new(path)), uid).is_err());
    }
    let pki = Pki::new();
    let directory = pki.0.join("station");
    assert!(super::station_socket(Some(directory.as_os_str()), uid).is_err());
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o750)).unwrap();
    assert_eq!(
        super::station_socket(Some(directory.as_os_str()), uid),
        Ok(directory.join("api.sock"))
    );
    assert!(super::station_socket(Some(directory.as_os_str()), uid ^ 1).is_err());
    let alias = pki.0.join("alias");
    symlink(&directory, &alias).unwrap();
    let parent_alias = pki.0.join("parent-alias");
    symlink(&pki.0, &parent_alias).unwrap();
    assert!(super::station_socket(Some(parent_alias.join("station").as_os_str()), uid).is_err());
    assert!(super::station_socket(Some(alias.as_os_str()), uid).is_err());
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o770)).unwrap();
    assert!(super::station_socket(Some(directory.as_os_str()), uid).is_err());
}

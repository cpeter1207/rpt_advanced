//! Exercise admission through an actual rustls client and TCP connection.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rptadv_peer_support::https::{
    CoordinatorInbox, Listener, OriginPolicy, ServerIdentity, ServiceId, ServiceTrust, StatusMeter,
    StatusResyncReason, StatusStream,
};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{
    Message, WebSocket,
    protocol::{Role, frame::coding::CloseCode},
};

#[path = "support/https_pki.rs"]
mod pki;
use pki::Pki;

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

    fn start(&self, trust: ServiceTrust) -> (Listener, CoordinatorInbox) {
        Listener::start(
            "127.0.0.1:0".parse().unwrap(),
            ServerIdentity::new(vec![self.cert("server")], self.key("server")),
            trust,
            OriginPolicy::new(
                vec!["localhost".into()],
                vec!["https://console.local".into()],
            )
            .unwrap(),
        )
        .unwrap()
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

#[test]
fn pinned_tls12_accepts_a_signed_request_and_rejects_ambiguous_identity_sets() {
    let pki = Pki::new();
    let pin = ServiceTrust::leaf_pin(&pki.cert("cli"));
    let identities = vec![
        (pin, ServiceId::new("first").unwrap()),
        (pin, ServiceId::new("second").unwrap()),
    ];
    assert!(matches!(
        ServiceTrust::new(vec![pki.cert("client")], identities),
        Err(rptadv_peer_support::https::TransportError::Policy)
    ));

    let trust = pki.trust("client", &[("cli", "fixture-cli")]);
    assert_eq!(format!("{trust:?}"), "ServiceTrust");
    let (listener, mut inbox) = pki.start(trust);
    let mut client = connect(
        listener.local_addr(),
        pki.client_versions("backend", Some("cli"), &[&rustls::version::TLS12]),
        "localhost",
    );
    send(&mut client, GET).unwrap();
    claim(&mut inbox).respond(hyper::Response::new(Vec::new()));
    assert_eq!(status(&mut client).unwrap(), 200);
    assert_eq!(
        client.get_ref().conn.protocol_version(),
        Some(rustls::ProtocolVersion::TLSv1_2)
    );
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

#[test]
fn invalid_status_stream_upgrades_are_rejected_before_claim() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let config = pki.client("backend", Some("cli"));
    for (version, protocol, origin, expected) in [
        ("12", "rptadv.status.v1", "https://console.local", 400),
        ("13", "other", "https://console.local", 400),
        ("13", "rptadv.status.v1", "https://other.local", 403),
    ] {
        let mut conn = connect(listener.local_addr(), config.clone(), "localhost");
        let request = format!(
            "GET /api/v1/status/stream/ HTTP/1.1\r\nHost: localhost\r\nOrigin: {origin}\r\n\
             Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: {version}\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: {protocol}\r\n\r\n"
        );
        send(&mut conn, request.as_bytes()).unwrap();
        assert_eq!(status(&mut conn).unwrap(), expected);
        assert!(inbox.try_recv().is_none());
    }

    let mut conn = connect(listener.local_addr(), config, "localhost");
    send(&mut conn, GET).unwrap();
    let request = claim(&mut inbox);
    let (publisher, stream) =
        StatusStream::new("boot".into(), vec![json!({"complete":true})], None);
    assert!(!request.is_status_upgrade());
    request.respond_status_stream(stream);
    assert_eq!(status(&mut conn).unwrap(), 400);
    assert!(!publisher.is_open());
}

#[test]
fn status_listener_distinguishes_partial_proxy_offers_from_ordinary_gets() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let config = pki.client("backend", Some("cli"));
    let get = |forwarded: &str| {
        let mut client = connect(listener.local_addr(), config.clone(), "localhost");
        let request =
            format!("GET /api/v1/status/stream/ HTTP/1.1\r\nHost: localhost\r\n{forwarded}\r\n");
        send(&mut client, request.as_bytes()).unwrap();
        client
    };

    // Proxy forwarded WebSocket metadata without forwarding the hop-by-hop upgrade.
    for header in [
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
        "Sec-WebSocket-Protocol: rptadv.status.v1\r\n",
    ] {
        let mut client = get(header);
        assert_eq!(status(&mut client).unwrap(), 400);
        assert!(inbox.try_recv().is_none());
    }

    let mut ordinary = get("");
    let request = claim(&mut inbox);
    assert_eq!(request.target.path(), "/api/v1/status/stream/");
    assert!(!request.is_status_upgrade());
    request.respond(
        hyper::Response::builder()
            .status(426)
            .header("upgrade", "websocket")
            .body(Vec::new())
            .unwrap(),
    );
    assert_eq!(status(&mut ordinary).unwrap(), 426);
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

fn expect_close(client: &mut StatusSocket, expected: CloseCode) {
    let Message::Close(Some(close)) = client.read().unwrap() else {
        panic!("expected a WebSocket Close frame");
    };
    assert_eq!(close.code, expected);
}

fn meter(key: &str, value: Value) -> StatusMeter {
    StatusMeter::new(key.into(), Arc::new(value))
}

#[test]
fn status_stream_negotiates_independent_compressed_frames_over_tls() {
    use flate2::{Decompress, FlushDecompress};
    use tokio_tungstenite::tungstenite::protocol::frame::{
        Frame, FrameSocket,
        coding::{Control, Data, OpCode},
    };

    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let mut conn = connect(
        listener.local_addr(),
        pki.client("backend", Some("cli")),
        "localhost",
    );
    send_status(
        &mut conn,
        "localhost",
        "Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits; server_max_window_bits=\"15\"\r\n",
    );
    let admitted = claim(&mut inbox);
    let (_publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), None);
    let page = |index, complete| {
        json!({
            "state_cursor":"20", "page_index":index, "complete":complete,
            "ports": vec![json!({"name":"Repeater", "receiver":{"cos":false,"ctcss":false}}); 32],
        })
    };
    let pages = vec![page(0, false), page(1, true)];
    stream.set_snapshot_pages(pages.clone());
    admitted.respond_status_stream(stream);
    assert_eq!(
        status_upgrade(&mut conn).as_deref(),
        Some("permessage-deflate; server_no_context_takeover; server_max_window_bits=15")
    );
    let buffered = conn.buffer().to_vec();
    let mut frames = FrameSocket::from_partially_read(conn.into_inner(), buffered);
    for (index, expected) in pages.into_iter().enumerate() {
        let frame = frames.read(Some(8 * 1024)).unwrap().unwrap();
        let header = frame.header();
        assert!(header.is_final && header.rsv1);
        assert_eq!(header.opcode, OpCode::Data(Data::Text));
        let mut compressed = frame.into_payload().to_vec();
        assert!(compressed.len() < serde_json::to_vec(&expected).unwrap().len());
        compressed.extend([0, 0, 255, 255]);
        let mut decompress = Decompress::new(false);
        let mut output = Vec::with_capacity(8 * 1024);
        decompress
            .decompress_vec(&compressed, &mut output, FlushDecompress::Sync)
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!({"type":"snapshot","boot_id":"boot","seq":(index+1).to_string(),"data":expected})
        );
    }
    let mut ping = Frame::ping(&b"ping"[..]);
    ping.header_mut().mask = Some([0x12, 0x34, 0x56, 0x78]);
    frames.send(ping).unwrap();
    let pong = frames.read(Some(125)).unwrap().unwrap();
    assert!(!pong.header().rsv1);
    assert_eq!(pong.header().opcode, OpCode::Control(Control::Pong));
    assert_eq!(&pong.into_payload()[..], b"ping");
}

#[test]
fn status_stream_orders_snapshot_pages_state_and_latest_meters() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let mut conn = connect(
        listener.local_addr(),
        pki.client("backend", Some("cli")),
        "localhost",
    );
    send_status(&mut conn, "localhost", "");
    let admitted = claim(&mut inbox);
    assert!(admitted.is_status_upgrade());
    assert_eq!(admitted.actor.as_str(), "cli");
    assert_eq!(admitted.target.query(), Some("port=example"));
    let page =
        |index, complete| json!({"state_cursor":"20","page_index":index,"complete":complete});
    let (publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), Some(10));
    assert!(publisher.event(Arc::new(json!({"state_cursor":"21","kind":"rx.keyed"}))));
    assert!(publisher.event(Arc::new(json!({"state_cursor":"22","kind":"rx.unkeyed"}))));
    publisher.meters(&[meter("rx", json!({"epoch":"1","peak_dbfs":-12.0}))]);
    publisher.invalidate_meters();
    publisher.meters(&[meter("rx", json!({"epoch":"2","peak_dbfs":-6.0}))]);
    publisher.meters(&[meter("rx", json!({"epoch":"2","peak_dbfs":-3.0}))]);
    let pages = vec![page(0, false), page(1, true)];
    stream.set_snapshot_pages(pages.clone());
    admitted.respond_status_stream(stream);

    let mut socket = status_socket(conn);
    for (idx, expected) in pages.into_iter().enumerate() {
        assert_eq!(
            status_frame(&mut socket),
            json!({"type":"snapshot","boot_id":"boot","seq":(idx+1).to_string(),"data":expected})
        );
    }
    assert_eq!(
        status_frame(&mut socket),
        json!({"type":"event","boot_id":"boot","seq":"3","state_cursor":"21","kind":"rx.keyed"})
    );
    assert_eq!(
        status_frame(&mut socket),
        json!({"type":"event","boot_id":"boot","seq":"4","state_cursor":"22","kind":"rx.unkeyed"})
    );
    assert_eq!(
        status_frame(&mut socket),
        json!({"type":"meters","boot_id":"boot","seq":"5","superseded_meters":"1",
               "data":[{"epoch":"2","peak_dbfs":-3.0}]})
    );
    socket
        .send(Message::Ping(b"through-mtls".to_vec().into()))
        .unwrap();
    assert_eq!(
        socket.read().unwrap(),
        Message::Pong(b"through-mtls".to_vec().into())
    );
    socket
        .send(Message::text(r#"{"action":"radio.key"}"#))
        .unwrap();
    expect_close(&mut socket, CloseCode::Policy);
    assert!(
        inbox.try_recv().is_none(),
        "application frame reached the coordinator"
    );
}

#[test]
fn status_stream_divides_large_meter_batches_without_resync() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let mut connection = connect(
        listener.local_addr(),
        pki.client("backend", Some("cli")),
        "localhost",
    );
    send_status(&mut connection, "localhost", "");
    let admitted = claim(&mut inbox);
    let (publisher, stream) =
        StatusStream::new("boot".into(), vec![json!({"complete":true})], Some(10));
    publisher.meters(&[
        meter(
            "a",
            json!({"signal":"a","fixture":"a".repeat(2 * 1024 * 1024)}),
        ),
        meter(
            "b",
            json!({"signal":"b","fixture":"b".repeat(2 * 1024 * 1024 + 8192)}),
        ),
    ]);
    admitted.respond_status_stream(stream);

    let mut socket = status_socket(connection);
    assert_eq!(status_frame(&mut socket)["type"], "snapshot");
    for (seq, signal) in [("2", "a"), ("3", "b")] {
        let message = socket.read().unwrap();
        let text = message.to_text().unwrap();
        assert!(text.len() <= 4 * 1024 * 1024);
        let frame: Value = serde_json::from_str(text).unwrap();
        assert_eq!(frame["type"], "meters");
        assert_eq!(frame["seq"], seq);
        assert_eq!(frame["data"].as_array().unwrap().len(), 1);
        assert_eq!(frame["data"][0]["signal"], signal);
    }
}

#[test]
fn status_stream_resyncs_when_a_single_observation_exceeds_its_frame_bound() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let config = pki.client("backend", Some("cli"));
    for oversized_meter in [false, true] {
        let mut connection = connect(listener.local_addr(), config.clone(), "localhost");
        send_status(&mut connection, "localhost", "");
        let admitted = claim(&mut inbox);
        let oversized = json!({"fixture": "x".repeat(5 * 1024 * 1024)});
        let (publisher, stream) = if oversized_meter {
            let (publisher, stream) =
                StatusStream::new("boot".into(), vec![json!({"complete":true})], Some(10));
            publisher.meters(&[meter("rx", oversized)]);
            (publisher, stream)
        } else {
            StatusStream::new("boot".into(), vec![oversized], None)
        };
        admitted.respond_status_stream(stream);

        let mut socket = status_socket(connection);
        let sequence = if oversized_meter {
            assert_eq!(
                status_frame(&mut socket),
                json!({"type":"snapshot","boot_id":"boot","seq":"1","data":{"complete":true}})
            );
            "2"
        } else {
            "1"
        };
        assert_eq!(
            status_frame(&mut socket),
            json!({"type":"resync_required","boot_id":"boot","seq":sequence,"reason":"producer_loss"})
        );
        expect_close(&mut socket, CloseCode::Again);
        drop(publisher);
    }
}

#[test]
fn status_stream_reports_overflow_while_regular_get_remains_available() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let config = pki.client("backend", Some("cli"));
    let mut slow = connect(listener.local_addr(), config.clone(), "localhost");
    send_status(&mut slow, "localhost", "");
    let admitted = claim(&mut inbox);
    let (publisher, stream) = StatusStream::new(
        "boot".into(),
        vec![json!({"complete":true,"fixture":"x".repeat(4 * 1024 * 1024 - 100)})],
        Some(10),
    );
    admitted.respond_status_stream(stream);
    let mut slow = status_socket(slow);
    let event = Arc::new(json!({"kind":"test"}));
    assert!((0..2048).any(|_| !publisher.event(event.clone())));
    assert!(!publisher.is_open());
    assert!(!publisher.event(event));
    publisher.meters(&[meter(
        "rx",
        json!({"signal":"rx","epoch":"1","peak_dbfs":-12.0}),
    )]);

    let mut fast = connect(listener.local_addr(), config, "localhost");
    send(&mut fast, GET).unwrap();
    claim(&mut inbox).respond(
        hyper::Response::builder()
            .status(204)
            .body(Vec::new())
            .unwrap(),
    );
    assert_eq!(status(&mut fast).unwrap(), 204);

    assert_eq!(status_frame(&mut slow)["type"], "snapshot");
    assert_eq!(
        status_frame(&mut slow),
        json!({"type":"resync_required","boot_id":"boot","seq":"2","reason":"state_overflow"})
    );
    expect_close(&mut slow, CloseCode::Again);
}

#[test]
fn status_stream_retries_with_a_fresh_snapshot_after_producer_loss() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let config = pki.client("backend", Some("cli"));
    let open = || connect(listener.local_addr(), config.clone(), "localhost");

    let mut interrupted = open();
    send_status(&mut interrupted, "localhost", "");
    let admitted = claim(&mut inbox);
    assert!(admitted.is_status_upgrade());
    let (publisher, stream) =
        StatusStream::new("boot".into(), vec![json!({"name":"old station"})], None);
    publisher.resync(StatusResyncReason::ProducerLoss);
    admitted.respond_status_stream(stream);
    assert_eq!(status(&mut interrupted).unwrap(), 503);
    assert!(!publisher.is_open());

    let mut retried = open();
    send_status(&mut retried, "localhost", "");
    let admitted = claim(&mut inbox);
    let (publisher, stream) =
        StatusStream::new("boot".into(), vec![json!({"name":"current station"})], None);
    admitted.respond_status_stream(stream);
    let mut socket = status_socket(retried);
    assert_eq!(
        status_frame(&mut socket),
        json!({"type":"snapshot","boot_id":"boot","seq":"1","data":{"name":"current station"}})
    );

    publisher.resync(StatusResyncReason::ProducerLoss);
    assert_eq!(
        status_frame(&mut socket),
        json!({"type":"resync_required","boot_id":"boot","seq":"2","reason":"producer_loss"})
    );
    expect_close(&mut socket, CloseCode::Again);
}

#[test]
fn status_stream_viewers_do_not_consume_regular_http_capacity() {
    const VIEWERS: usize = 24;
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let config = pki.client("backend", Some("cli"));
    let connect_local = || connect(listener.local_addr(), config.clone(), "localhost");
    let open = |inbox: &mut CoordinatorInbox| {
        let mut conn = connect_local();
        send_status(&mut conn, "localhost", "");
        let request = claim(inbox);
        let proof = request.connection.clone();
        let (publisher, stream) =
            StatusStream::new("boot".into(), vec![json!({"complete":true})], Some(10));
        request.respond_status_stream(stream);
        let mut socket = status_socket(conn);
        assert_eq!(status_frame(&mut socket)["type"], "snapshot");
        (socket, publisher, proof)
    };
    let mut viewers = (0..VIEWERS).map(|_| open(&mut inbox)).collect::<Vec<_>>();

    let mut http = connect_local();
    send(&mut http, GET).unwrap();
    let ordinary = claim(&mut inbox);
    assert!(!ordinary.is_status_upgrade());
    ordinary.respond(
        hyper::Response::builder()
            .status(204)
            .body(Vec::new())
            .unwrap(),
    );
    assert_eq!(status(&mut http).unwrap(), 204);
    assert!(viewers.iter().all(|(_, _, proof)| proof.is_alive()));

    let (mut closed, publisher, proof) = viewers.pop().unwrap();
    closed.close(None).unwrap();
    assert!(closed.read().unwrap().is_close());
    drop(closed);
    let deadline = Instant::now() + Duration::from_secs(2);
    while proof.is_alive() {
        assert!(Instant::now() < deadline, "closed viewer was not drained");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!publisher.is_open());
    assert!(!publisher.event(Arc::new(json!({"kind":"rx.keyed","state_cursor":"21"}))));
    publisher.meters(&[meter(
        "rx",
        json!({"signal":"rx","epoch":"1","peak_dbfs":-12.0}),
    )]);

    let (mut replacement, publisher, proof) = open(&mut inbox);
    assert!(publisher.event(Arc::new(json!({"kind":"rx.unkeyed","state_cursor":"22"}))));
    let reading = json!({"signal":"rx","epoch":"2","peak_dbfs":-6.0});
    publisher.meters(&[meter("rx", reading.clone())]);
    assert_eq!(
        status_frame(&mut replacement),
        json!({"type":"event","boot_id":"boot","seq":"2","kind":"rx.unkeyed","state_cursor":"22"})
    );
    assert_eq!(
        status_frame(&mut replacement),
        json!({"type":"meters","boot_id":"boot","seq":"3","superseded_meters":"0","data":[reading]})
    );
    // Stopping admission clears the trust snapshot before the listener's stop
    // notification can be observed. The stream should report normal shutdown.
    drop(inbox);
    expect_close(&mut replacement, CloseCode::Away);
    drop(listener);
    assert!(!publisher.is_open());
    assert!(!proof.is_alive());
    for (mut socket, publisher, proof) in viewers {
        expect_close(&mut socket, CloseCode::Away);
        assert!(!publisher.is_open());
        assert!(!proof.is_alive());
    }
}

#[test]
fn status_stream_revalidates_trust_and_shuts_down_authenticated_connections() {
    let pki = Pki::new();
    let allow = &[("cli", "cli")];
    let (mut listener, mut inbox) = pki.start(pki.trust("client", allow));
    let config = pki.client("backend", Some("cli"));
    for (pages, expected) in [(vec![], 503), (vec![json!({"complete":true})], 403)] {
        let mut conn = connect(listener.local_addr(), config.clone(), "localhost");
        send_status(&mut conn, "localhost", "");
        let admitted = claim(&mut inbox);
        let (publisher, stream) = StatusStream::new("boot".into(), pages, None);
        if expected == 403 {
            listener.replace_trust(pki.trust("client", &[])).unwrap();
        }
        admitted.respond_status_stream(stream);
        assert_eq!(status(&mut conn).unwrap(), expected);
        assert!(!publisher.is_open());
        listener.replace_trust(pki.trust("client", allow)).unwrap();
    }
    let mut open = |listener: &Listener| {
        let mut conn = connect(listener.local_addr(), config.clone(), "localhost");
        send_status(&mut conn, "localhost", "");
        let admitted = claim(&mut inbox);
        let proof = admitted.connection.clone();
        let (publisher, stream) =
            StatusStream::new("boot".into(), vec![json!({"complete":true})], None);
        admitted.respond_status_stream(stream);
        let mut socket = status_socket(conn);
        assert_eq!(status_frame(&mut socket)["type"], "snapshot");
        (socket, publisher, proof)
    };
    let (mut revoked, publisher, proof) = open(&listener);
    listener.replace_trust(pki.trust("client", &[])).unwrap();
    publisher.event(Arc::new(
        json!({"kind":"must_not_be_written_after_revocation"}),
    ));
    expect_close(&mut revoked, CloseCode::Policy);
    listener.replace_trust(pki.trust("client", allow)).unwrap();
    let (mut reconnected, new_publisher, new_proof) = open(&listener);
    assert!(!proof.same_connection(&new_proof));
    drop(listener);
    expect_close(&mut reconnected, CloseCode::Away);
    assert!(!publisher.is_open());
    assert!(!new_publisher.is_open());
    assert!(!proof.is_alive());
    assert!(!new_proof.is_alive());
}

#[test]
fn upgraded_status_stream_cannot_outlive_its_certificate() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("short", "short")]));
    let mut conn = connect(
        listener.local_addr(),
        pki.client("backend", Some("short")),
        "localhost",
    );
    conn.get_mut()
        .sock
        .set_read_timeout(Some(Duration::from_secs(7)))
        .unwrap();
    send_status(&mut conn, "localhost", "");
    let admitted = claim(&mut inbox);
    let (_publisher, stream) =
        StatusStream::new("boot".into(), vec![json!({"complete":true})], None);
    admitted.respond_status_stream(stream);
    let mut socket = status_socket(conn);
    assert_eq!(status_frame(&mut socket)["type"], "snapshot");
    expect_close(&mut socket, CloseCode::Policy);
}

#[test]
fn status_stream_requires_pong_for_server_idle_ping() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let config = pki.client("backend", Some("cli"));
    let mut open = || {
        let mut conn = connect(listener.local_addr(), Arc::clone(&config), "localhost");
        conn.get_mut()
            .sock
            .set_read_timeout(Some(Duration::from_secs(25)))
            .unwrap();
        send_status(&mut conn, "localhost", "");
        let admitted = claim(&mut inbox);
        let (publisher, stream) =
            StatusStream::new("boot".into(), vec![json!({"complete":true})], None);
        admitted.respond_status_stream(stream);
        let mut socket = status_socket(conn);
        assert_eq!(status_frame(&mut socket)["type"], "snapshot");
        (socket, publisher)
    };

    let (mut unanswered, unanswered_publisher) = open();
    let (mut answered, publisher) = open();

    let Message::Ping(unanswered_nonce) = unanswered.read().unwrap() else {
        panic!("expected an idle Ping for the first viewer");
    };
    // A legal unsolicited Pong replaces tungstenite's queued automatic reply.
    // It does not acknowledge the server's nonce.
    let unsolicited = b"previous".to_vec().into();
    assert_ne!(unanswered_nonce, unsolicited);
    unanswered.send(Message::Pong(unsolicited)).unwrap();
    assert!(unanswered_publisher.event(Arc::new(json!({"kind":"port.changed"}))));
    assert_eq!(
        status_frame(&mut unanswered),
        json!({"type":"event","boot_id":"boot","seq":"2","kind":"port.changed"})
    );
    let Message::Ping(answered_nonce) = answered.read().unwrap() else {
        panic!("expected an idle Ping for the second viewer");
    };
    answered.flush().unwrap();

    let Message::Close(Some(closed)) = unanswered.read().unwrap() else {
        panic!("expected to close the viewer without a matching Pong");
    };
    assert_eq!(closed.code, CloseCode::Away);
    assert_eq!(closed.reason, "heartbeat_timeout");

    let Message::Ping(next_nonce) = answered.read().unwrap() else {
        panic!("expected another idle Ping after acknowledging the first");
    };
    assert_ne!(next_nonce, answered_nonce);
    answered.flush().unwrap();
    assert!(publisher.event(Arc::new(json!({"kind":"port.changed"}))));
    assert_eq!(
        status_frame(&mut answered),
        json!({"type":"event","boot_id":"boot","seq":"2","kind":"port.changed"})
    );
}

#[test]
fn status_stream_closes_when_the_publisher_retires() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let mut conn = connect(
        listener.local_addr(),
        pki.client("backend", Some("cli")),
        "localhost",
    );
    send_status(&mut conn, "localhost", "");
    let admitted = claim(&mut inbox);
    let connection = admitted.connection.clone();
    let (publisher, stream) =
        StatusStream::new("boot".into(), vec![json!({"complete":true})], None);
    admitted.respond_status_stream(stream);
    let mut socket = status_socket(conn);
    assert_eq!(
        status_frame(&mut socket),
        json!({"type":"snapshot","boot_id":"boot","seq":"1","data":{"complete":true}})
    );
    assert!(connection.is_alive());
    drop(publisher);

    let Message::Close(Some(closed)) = socket.read().unwrap() else {
        panic!("expected normal closure after the producer retires");
    };
    assert_eq!(closed.code, CloseCode::Away);
    assert_eq!(closed.reason, "publisher_stopped");
    let deadline = Instant::now() + Duration::from_secs(4);
    while connection.is_alive() {
        assert!(
            Instant::now() < deadline,
            "retired status stream was not drained"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn authenticates_distinct_services_and_withdraws_open_connections() {
    let pki = Pki::new();
    let allowed = &[
        ("cli", "cli"),
        ("apache", "apache"),
        ("nginx", "nginx"),
        ("wrong", "cli"),
        ("expired", "cli"),
    ];
    let (mut listener, mut inbox) = pki.start(pki.trust("client", allowed));
    for (client, actor) in &allowed[..3] {
        let config = pki.client("backend", Some(client));
        let mut conn = connect(listener.local_addr(), Arc::clone(&config), "localhost");
        send(&mut conn, GET).unwrap();
        let admitted = claim(&mut inbox);
        assert_eq!(admitted.actor.as_str(), *actor);
        assert_eq!(admitted.target.as_str(), "/health");
        admitted.respond(
            hyper::Response::builder()
                .status(204)
                .body(Vec::new())
                .unwrap(),
        );
        assert_eq!(status(&mut conn).unwrap(), 204);
        assert_eq!(
            conn.get_ref().conn.handshake_kind(),
            Some(rustls::HandshakeKind::Full)
        );
        listener.replace_trust(pki.trust("client", &[])).unwrap();
        send(&mut conn, GET).unwrap();
        assert_eq!(status(&mut conn).unwrap(), 403);
        let mut fresh = connect(listener.local_addr(), config, "localhost");
        assert!(
            send(&mut fresh, GET)
                .and_then(|()| status(&mut fresh))
                .is_err()
        );
        assert!(inbox.try_recv().is_none());
        listener
            .replace_trust(pki.trust("client", allowed))
            .unwrap();
    }
    for (ca, name, dns) in [
        ("backend", None, "localhost"),
        ("backend", Some("unlisted"), "localhost"),
        ("backend", Some("stranger"), "localhost"),
        ("backend", Some("expired"), "localhost"),
        ("backend", Some("wrong"), "localhost"),
        ("foreign", Some("cli"), "localhost"),
        ("backend", Some("cli"), "wrong.local"),
    ] {
        let mut conn = connect(listener.local_addr(), pki.client(ca, name), dns);
        assert!(
            send(&mut conn, GET)
                .and_then(|()| status(&mut conn))
                .is_err()
        );
        assert!(inbox.try_recv().is_none());
    }
}
#[test]
fn enforces_origin_media_uri_and_streamed_body_bounds_before_claim() {
    let pki = Pki::new();
    let (mut listener, mut inbox) =
        pki.start(pki.trust("client", &[("cli", "provisioned-service")]));
    let config = pki.client("backend", Some("cli"));
    let valid = |target: &str, other: &str| {
        format!(
            "PATCH {target} HTTP/1.1\r\nHost: localhost\r\n{other}Content-Type: application/json-patch+json\r\nContent-Length: 2\r\n\r\n[]"
        )
    };
    for (wire, expected) in [
        ("GET / HTTP/1.1\r\nHost: untrusted.local\r\n\r\n".into(), 403),
        ("GET / HTTP/1.1\r\nHost: localhost\r\nHost: localhost\r\n\r\n".into(), 400),
        (valid("/", "Origin: https://untrusted.local\r\n"), 403),
        (valid("/", "Authorization: Bearer rptadv_fixture\r\n"), 403),
        (valid("/", "X-HTTP-Method-Override: GET\r\n"), 400),
        (valid("/", "Content-Encoding: gzip\r\n"), 415),
        ("OPTIONS * HTTP/1.1\r\nHost: localhost\r\n\r\n".into(), 400),
        ("PATCH / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json-patch+json\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n".into(), 415),
        (valid("https://elsewhere.local/a", ""), 400),
        (valid("//user@elsewhere.local/a", ""), 400),
        (valid(&format!("/{}", "x".repeat(3000)), ""), 414),
        ("PATCH / HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain\r\nContent-Length: 0\r\n\r\n".into(), 415),
        ("PUT / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/hal+json\r\nContent-Length: 1048577\r\n\r\n".into(), 413),
        ("GET / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\n\r\nx".into(), 400),
        (format!("GET / HTTP/1.1\r\nHost: localhost\r\n{}\r\n", (0..65).map(|i|format!("X-{i}: 0\r\n")).collect::<String>()), 431),
        (format!("GET / HTTP/1.1\r\nHost: localhost\r\nX-Fill: {}\r\n\r\n", "x".repeat(17000)), 431),
    ] {
        let mut client = connect(listener.local_addr(), Arc::clone(&config), "localhost");
        send(&mut client, wire.as_bytes()).unwrap();
        assert_eq!(status(&mut client).unwrap(), expected);
        assert!(inbox.try_recv().is_none());
    }

    let mut client = connect(listener.local_addr(), Arc::clone(&config), "localhost");
    send(&mut client, valid("/profile#fragment", "Origin: https://console.local\r\nIf-Match: \"v1\"\r\nX-Forwarded-Client-Cert: synthetic\r\n").as_bytes()).unwrap();
    let request = claim(&mut inbox);
    assert_eq!(request.target.as_str(), "/profile");
    assert_eq!(request.actor.as_str(), "provisioned-service");
    assert_eq!(request.headers["if-match"], "\"v1\"");
    assert!(request.headers.get("authorization").is_none());
    assert!(request.headers.get("x-forwarded-client-cert").is_none());
    assert_eq!(request.body.as_bytes(), b"[]");
    assert_eq!(format!("{:?}", request.body), "RequestBody([redacted])");
    request.respond(
        hyper::Response::builder()
            .status(204)
            .body(Vec::new())
            .unwrap(),
    );
    assert_eq!(status(&mut client).unwrap(), 204);

    listener
        .replace_trust(pki.trust("foreign", &[("cli", "provisioned-service")]))
        .unwrap();
    send(&mut client, GET).unwrap();
    assert_eq!(status(&mut client).unwrap(), 403);
    assert!(inbox.try_recv().is_none());

    let result = Listener::start(
        "0.0.0.0:0".parse().unwrap(),
        ServerIdentity::new(vec![pki.cert("server")], pki.key("server")),
        pki.trust("client", &[]),
        OriginPolicy::new(vec!["localhost".into()], vec![]).unwrap(),
    );
    assert!(result.is_err());
}
#[test]
fn accepts_a_full_announcement_upload_with_a_separate_body_limit() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let addr = listener.local_addr();
    let config = pki.client("backend", Some("cli"));
    let announcement = "/api/v1/voice-messaging/announcements/";
    let body = format!(
        r#"{{"minutes":5,"pcm_s16le_48000":"{}"}}"#,
        "A".repeat(5_760_000)
    );
    let headers = |path, size| {
        format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/hal+json\r\nContent-Length: {size}\r\n\r\n"
        )
    };
    for (path, size) in [
        ("/api/v1/profile/", body.len()),
        (announcement, 6 * 1024 * 1024 + 1),
    ] {
        let mut client = connect(addr, config.clone(), "localhost");
        send(&mut client, headers(path, size).as_bytes()).unwrap();
        assert_eq!(status(&mut client).unwrap(), 413);
        assert!(inbox.try_recv().is_none());
    }

    let mut client = connect(addr, config, "localhost");
    send(&mut client, headers(announcement, body.len()).as_bytes()).unwrap();
    send(&mut client, body.as_bytes()).unwrap();
    let request = claim(&mut inbox);
    assert_eq!(request.body.as_bytes(), body.as_bytes());
    request.respond(
        hyper::Response::builder()
            .status(204)
            .body(Vec::new())
            .unwrap(),
    );
    assert_eq!(status(&mut client).unwrap(), 204);
}

#[test]
fn kept_session_expires_and_reconnect_performs_full_handshake() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("short", "short")]));
    let config = pki.client("backend", Some("short"));
    let mut kept = None;
    for _ in 0..2 {
        let mut client = connect(listener.local_addr(), Arc::clone(&config), "localhost");
        send(&mut client, GET).unwrap();
        claim(&mut inbox).respond(
            hyper::Response::builder()
                .status(204)
                .body(Vec::new())
                .unwrap(),
        );
        assert_eq!(status(&mut client).unwrap(), 204);
        assert_eq!(
            client.get_ref().conn.handshake_kind(),
            Some(rustls::HandshakeKind::Full)
        );
        kept = Some(client);
    }
    let mut kept = kept.unwrap();
    std::thread::sleep(Duration::from_secs(5));
    send(&mut kept, GET).unwrap();
    assert_eq!(status(&mut kept).unwrap(), 403);
    assert!(inbox.try_recv().is_none());
}

#[test]
fn queued_work_expires_or_is_withdrawn_and_claimed_work_survives_disconnect() {
    let pki = Pki::new();
    let proxy_trust = || {
        pki.trust("client", &[("nginx", "ingress")])
            .with_browser_principal_proxies([ServiceTrust::leaf_pin(&pki.cert("nginx"))])
            .unwrap()
    };
    let (mut listener, mut inbox) = pki.start(proxy_trust());
    let config = pki.client("backend", Some("nginx"));
    let address = listener.local_addr();
    let open = || connect(address, Arc::clone(&config), "localhost");
    let mut accepted_client = open();
    send(&mut accepted_client, GET).unwrap();
    let accepted = claim(&mut inbox);
    drop(accepted_client);

    for outcome in ["expiry", "renew", "withdraw"] {
        let mut connected = Vec::new();
        for _ in 0..9 {
            let mut client = open();
            send(&mut client, GET).unwrap();
            claim(&mut inbox).respond(
                hyper::Response::builder()
                    .status(204)
                    .body(Vec::new())
                    .unwrap(),
            );
            assert_eq!(status(&mut client).unwrap(), 204);
            connected.push(client);
        }
        // Scheduling across sockets is unordered. The first immediate 503 proves the
        // queue filled, independent of which client was the ninth to reach dispatch.
        std::thread::scope(|scope| {
            let (ready, results) = std::sync::mpsc::channel();
            let wire: &[u8] = if outcome == "renew" {
                b"GET / HTTP/1.1\r\nHost: localhost\r\nX-Rpt-Advanced-Oidc-Issuer: https://fixture.local\r\nX-Rpt-Advanced-Oidc-Subject: operator\r\n\r\n"
            } else {
                GET
            };
            for mut client in connected {
                send(&mut client, wire).unwrap();
                let ready = ready.clone();
                scope.spawn(move || ready.send(status(&mut client).unwrap()).unwrap());
            }
            assert_eq!(results.recv_timeout(Duration::from_secs(1)).unwrap(), 503);
            if outcome == "renew" {
                listener.replace_trust(proxy_trust()).unwrap();
                for _ in 0..8 {
                    let request = claim(&mut inbox);
                    assert_eq!(
                        request.browser_principal().unwrap().issuer(),
                        "https://fixture.local"
                    );
                    request.respond(
                        hyper::Response::builder()
                            .status(204)
                            .body(Vec::new())
                            .unwrap(),
                    );
                }
            } else if outcome == "withdraw" {
                listener.replace_trust(pki.trust("client", &[])).unwrap();
                assert!(inbox.try_recv().is_none());
            }
            for _ in 0..8 {
                assert_eq!(
                    results.recv_timeout(Duration::from_secs(4)).unwrap(),
                    match outcome {
                        "renew" => 204,
                        "withdraw" => 403,
                        _ => 503,
                    }
                );
            }
        });
        assert!(inbox.try_recv().is_none());
    }
    drop(listener);
    assert!(inbox.try_recv().is_none());
    assert_eq!(accepted.actor.as_str(), "ingress");
    accepted.respond(
        hyper::Response::builder()
            .status(204)
            .body(Vec::new())
            .unwrap(),
    );
}

#[test]
fn claimed_work_has_a_separate_bounded_reply_window() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let config = pki.client("backend", Some("cli"));
    let open = || connect(listener.local_addr(), config.clone(), "localhost");

    let mut unanswered = open();
    unanswered
        .get_ref()
        .sock
        .set_read_timeout(Some(Duration::from_secs(24)))
        .unwrap();
    send(&mut unanswered, GET).unwrap();
    let unanswered_request = claim(&mut inbox);

    let mut finishing = open();
    send(&mut finishing, GET).unwrap();
    let finishing_request = claim(&mut inbox);

    // This later request's admission deadline elapses while the earlier
    // requests are already claimed and waiting for their separate replies.
    let mut unclaimed = open();
    send(&mut unclaimed, GET).unwrap();
    assert_eq!(status(&mut unclaimed).unwrap(), 503);
    finishing_request.respond(
        hyper::Response::builder()
            .status(204)
            .body(Vec::new())
            .unwrap(),
    );
    assert_eq!(status(&mut finishing).unwrap(), 204);

    assert_eq!(status(&mut unanswered).unwrap(), 504);
    drop(unanswered_request);
    assert!(inbox.try_recv().is_none());
}

#[test]
fn bounds_chunked_bodies_and_stops_workers_with_stalled_connections() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let addr = listener.local_addr();
    let config = pki.client("backend", Some("cli"));
    let mut client = connect(addr, Arc::clone(&config), "localhost");
    send(&mut client, b"PATCH / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json-patch+json\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n[\r\n1\r\n]\r\n0\r\n\r\n").unwrap();
    let request = claim(&mut inbox);
    assert_eq!(request.body.as_bytes(), b"[]");
    request.respond(
        hyper::Response::builder()
            .status(204)
            .body(Vec::new())
            .unwrap(),
    );
    assert_eq!(status(&mut client).unwrap(), 204);
    let block = vec![b' '; 65536];
    send(&mut client, b"PATCH / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json-patch+json\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
    for _ in 0..16 {
        send(&mut client, b"10000\r\n").unwrap();
        send(&mut client, &block).unwrap();
        send(&mut client, b"\r\n").unwrap();
    }
    send(&mut client, b"1\r\nx\r\n0\r\n\r\n").unwrap();
    assert_eq!(status(&mut client).unwrap(), 413);
    assert!(inbox.try_recv().is_none());

    let mut slow = connect(addr, Arc::clone(&config), "localhost");
    slow.get_mut()
        .sock
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    send(&mut slow, b"PUT / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/hal+json\r\nContent-Length: 2\r\n\r\n{").unwrap();
    assert_eq!(status(&mut slow).unwrap(), 408);
    assert!(inbox.try_recv().is_none());
    let mut waiting = connect(addr, config, "localhost");
    send(&mut waiting, GET).unwrap();
    let mut stalled = Vec::new();
    for _ in 0..4 {
        stalled.push(TcpStream::connect(addr).unwrap());
    }
    let start = Instant::now();
    drop(listener);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(inbox.try_recv().is_none());
    assert!(TcpStream::connect(addr).is_err());
}

#[path = "fixtures/https_proxy.rs"]
mod proxy;
#[test]
fn bounds_handshakes_connections_and_incomplete_request_headers() {
    use std::io::Read;
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let addr = listener.local_addr();
    let cfg = pki.client("backend", Some("cli"));
    let mut stalled = Vec::new();
    for _ in 0..4 {
        let socket = TcpStream::connect(addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stalled.push(socket);
    }
    let mut extra = connect(addr, cfg.clone(), "localhost");
    assert!(
        send(&mut extra, GET)
            .and_then(|()| status(&mut extra))
            .is_err()
    );
    for mut socket in stalled {
        assert_eq!(socket.read(&mut [0]).unwrap(), 0);
    }
    let mut clients = Vec::new();
    for _ in 0..16 {
        let mut client = connect(addr, cfg.clone(), "localhost");
        send(&mut client, GET).unwrap();
        claim(&mut inbox).respond(
            hyper::Response::builder()
                .status(204)
                .body(Vec::new())
                .unwrap(),
        );
        assert_eq!(status(&mut client).unwrap(), 204);
        clients.push(client);
    }
    let mut extra = connect(addr, cfg.clone(), "localhost");
    assert!(
        send(&mut extra, GET)
            .and_then(|()| status(&mut extra))
            .is_err()
    );
    let mut partial = clients.pop().unwrap();
    partial
        .get_mut()
        .sock
        .set_read_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    send(&mut partial, b"GET / HTTP/1.1\r\nHost:").unwrap();
    let start = Instant::now();
    let result = status(&mut partial);
    let elapsed = start.elapsed();
    match result {
        Ok(status) => assert_eq!(status, 408),
        Err(error) => assert!(!matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        )),
    }
    assert!(elapsed < Duration::from_secs(11));
    assert!(inbox.try_recv().is_none());
}

#[test]
fn rejects_invalid_method_syntax_before_handoff_and_checks_local_policy() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let mut client = connect(
        listener.local_addr(),
        pki.client("backend", Some("cli")),
        "localhost",
    );
    send(&mut client, b"G(ET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    assert_eq!(status(&mut client).unwrap(), 400);
    assert!(inbox.try_recv().is_none());
    assert!(ServiceId::new("header name\n").is_err());
    assert!(OriginPolicy::new(vec![], vec!["https://console.local".into()]).is_err());
    for (host, origin) in [
        ("a@localhost", "https://console.local"),
        ("localhost", "https://x@console.local"),
        ("localhost", "https://console.local/other"),
        ("localhost", "ftp://console.local"),
    ] {
        assert!(OriginPolicy::new(vec![host.into()], vec![origin.into()]).is_err());
    }
}
#[test]
fn browser_principal_is_per_request_and_requires_an_exact_proxy_pin() {
    let pki = Pki::new();
    let trust = || pki.trust("client", &[("cli", "management"), ("nginx", "management")]);
    let permitted = trust()
        .with_browser_principal_proxies([ServiceTrust::leaf_pin(&pki.cert("nginx"))])
        .unwrap();
    let (mut listener, mut inbox) = pki.start(permitted);
    let addr = listener.local_addr();
    let mut cli = connect(addr, pki.client("backend", Some("cli")), "localhost");
    let mut proxy = connect(addr, pki.client("backend", Some("nginx")), "localhost");
    let assertion = |subject: &str| {
        format!(
            "GET / HTTP/1.1\r\nHost: localhost\r\nOrigin: https://console.local\r\n\
             X-Rpt-Advanced-Oidc-Issuer: https://fixture.local/realms/test\r\n\
             X-Rpt-Advanced-Oidc-Subject: {subject}\r\n\r\n"
        )
    };
    let accept = |inbox: &mut CoordinatorInbox| {
        let request = claim(inbox);
        assert_eq!(request.actor.as_str(), "management");
        assert!(!request.headers.contains_key("x-rpt-advanced-oidc-issuer"));
        assert!(!request.headers.contains_key("x-rpt-advanced-oidc-subject"));
        let principal = request.browser_principal().cloned();
        request.respond(
            hyper::Response::builder()
                .status(204)
                .body(Vec::new())
                .unwrap(),
        );
        principal
    };

    send(&mut cli, GET).unwrap();
    assert!(accept(&mut inbox).is_none());
    assert_eq!(status(&mut cli).unwrap(), 204);
    send(&mut cli, assertion("subject-a").as_bytes()).unwrap();
    assert_eq!(status(&mut cli).unwrap(), 403);
    assert!(inbox.try_recv().is_none());

    send(&mut proxy, assertion("subject-a").as_bytes()).unwrap();
    let first = accept(&mut inbox).unwrap();
    assert_eq!(format!("{first:?}"), "BrowserPrincipal([redacted])");
    assert_eq!(status(&mut proxy).unwrap(), 204);
    send(&mut proxy, assertion("subject-b").as_bytes()).unwrap();
    let second = accept(&mut inbox).unwrap();
    assert_ne!(first, second);
    assert_eq!(status(&mut proxy).unwrap(), 204);
    send(&mut proxy, assertion("subject-a").as_bytes()).unwrap();
    assert_eq!(accept(&mut inbox), Some(first));
    assert_eq!(status(&mut proxy).unwrap(), 204);
    send(&mut proxy, GET).unwrap();
    assert!(accept(&mut inbox).is_none());
    assert_eq!(status(&mut proxy).unwrap(), 204);

    let valid_assertion = assertion("subject-a");
    let issuer = "https://fixture.local/realms/test";
    let without_issuer =
        valid_assertion.replace(&format!("X-Rpt-Advanced-Oidc-Issuer: {issuer}\r\n"), "");
    let invalid = [
        assertion(""),
        assertion("two words"),
        assertion(&"a".repeat(256)),
        assertion("subject-a\r\nX-Rpt-Advanced-Oidc-Subject: duplicate"),
        valid_assertion.replace(issuer, "http://fixture.local/realms/test"),
        valid_assertion.replace(issuer, "https://user@fixture.local/realms/test"),
        valid_assertion.replace(issuer, "https://fixture.local/realms/test?source=example"),
        valid_assertion.replace(issuer, "https://fixture.local/realms/test#settings"),
        valid_assertion.replace(
            issuer,
            &format!("https://fixture.local/{}", "x".repeat(2048)),
        ),
        without_issuer.replace(
            "X-Rpt-Advanced-Oidc-Subject: subject-a",
            "X-Rpt-Advanced-Linux-Username: example",
        ),
        without_issuer,
    ];
    for (case, wire) in invalid.into_iter().enumerate() {
        let mut invalid = connect(addr, pki.client("backend", Some("nginx")), "localhost");
        send(&mut invalid, wire.as_bytes()).unwrap();
        assert_eq!(
            status(&mut invalid).unwrap(),
            400,
            "invalid assertion {case}"
        );
        assert!(inbox.try_recv().is_none());
    }

    send(&mut proxy, b"PUT / HTTP/1.1\r\nHost: localhost\r\nOrigin: https://console.local\r\nX-Rpt-Advanced-Oidc-Issuer: https://fixture.local/realms/test\r\nX-Rpt-Advanced-Oidc-Subject: subject-a\r\nContent-Type: application/hal+json\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n").unwrap();
    assert_eq!(status(&mut proxy).unwrap(), 100);
    listener.replace_trust(trust()).unwrap();
    send(&mut proxy, b"{}").unwrap();
    assert_eq!(status(&mut proxy).unwrap(), 403);
    assert!(inbox.try_recv().is_none());
}

#[test]
fn machine_credentials_require_a_trusted_proxy_and_ingress_marker() {
    let pki = Pki::new();
    let trust = pki
        .trust("client", &[("cli", "management"), ("nginx", "management")])
        .with_browser_principal_proxies([ServiceTrust::leaf_pin(&pki.cert("nginx"))])
        .unwrap();
    let (listener, mut inbox) = pki.start(trust);
    let config = pki.client("backend", Some("nginx"));
    let machine_marker = "X-Rpt-Advanced-Oidc-Issuer: rptadv-machine-key\r\n";
    let key = "rptadv_fixture-test_key";
    let wire = |key: &str, headers: &str| {
        format!(
            "GET /health HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {key}\r\n{headers}\r\n"
        )
    };
    let oversized_key = format!("rptadv_{}", "x".repeat(128));
    let conflicting_subject = format!("{machine_marker}X-Rpt-Advanced-Oidc-Subject: fixture\r\n");
    let conflicting_username =
        format!("{machine_marker}X-Rpt-Advanced-Linux-Username: fixture\r\n");
    for (key, headers, expected) in [
        ("invalid", machine_marker, 401),
        (oversized_key.as_str(), machine_marker, 401),
        ("rptadv_invalid.value", machine_marker, 401),
        (key, "", 400),
        (
            key,
            "X-Rpt-Advanced-Oidc-Issuer: https://fixture.local\r\n",
            400,
        ),
        (key, conflicting_subject.as_str(), 400),
        (key, conflicting_username.as_str(), 400),
    ] {
        let mut client = connect(listener.local_addr(), config.clone(), "localhost");
        send(&mut client, wire(key, headers).as_bytes()).unwrap();
        assert_eq!(status(&mut client).unwrap(), expected);
        assert!(inbox.try_recv().is_none());
    }

    let mut client = connect(listener.local_addr(), config, "localhost");
    send(&mut client, wire(key, machine_marker).as_bytes()).unwrap();
    let request = claim(&mut inbox);
    assert_eq!(request.api_credential(), Some(key));
    assert!(request.browser_principal().is_none());
    assert!(!request.headers.contains_key("authorization"));
    request.respond(
        hyper::Response::builder()
            .status(204)
            .body(Vec::new())
            .unwrap(),
    );
    assert_eq!(status(&mut client).unwrap(), 204);
}

#[test]
fn revalidates_actor_after_receiving_a_streamed_body() {
    let pki = Pki::new();
    let (mut listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "before")]));
    let mut client = connect(
        listener.local_addr(),
        pki.client("backend", Some("cli")),
        "localhost",
    );
    send(&mut client, b"PUT / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/hal+json\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n").unwrap();
    assert_eq!(status(&mut client).unwrap(), 100);
    listener
        .replace_trust(pki.trust("client", &[("cli", "after")]))
        .unwrap();
    send(&mut client, b"{}").unwrap();
    assert_eq!(status(&mut client).unwrap(), 403);
    assert!(inbox.try_recv().is_none());
}
#[test]
fn review_real_http_response_preserves_representation_and_bounds_head_and_body() {
    use std::io::Read;
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let config = pki.client("backend", Some("cli"));
    let mut client = connect(listener.local_addr(), config.clone(), "localhost");
    send(&mut client, GET).unwrap();
    let mut response = hyper::Response::builder()
        .status(201)
        .version(hyper::Version::HTTP_10)
        .header("etag", "\"current\"")
        .header("content-type", "application/hal+json")
        .body(b"{}".to_vec())
        .unwrap();
    response
        .extensions_mut()
        .insert(hyper::ext::ReasonPhrase::from_static(b"Saved"));
    claim(&mut inbox).respond(response);
    let mut line = String::new();
    client.read_line(&mut line).unwrap();
    assert_eq!(line, "HTTP/1.1 201 Created\r\n");
    let mut headers = String::new();
    loop {
        line.clear();
        assert!(client.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line.to_ascii_lowercase());
    }
    assert!(headers.contains("etag: \"current\"\r\n"));
    assert!(headers.contains("content-type: application/hal+json\r\n"));
    let mut body = [0; 2];
    client.read_exact(&mut body).unwrap();
    assert_eq!(&body, b"{}");
    for reply in [
        hyper::Response::new(vec![0; 4 * 1024 * 1024 + 1]),
        hyper::Response::builder()
            .header("etag", "x".repeat(16 * 1024))
            .body(Vec::new())
            .unwrap(),
        (0..64)
            .fold(hyper::Response::builder(), |reply, index| {
                reply.header(format!("x-field-{index}"), "value")
            })
            .body(Vec::new())
            .unwrap(),
    ] {
        let mut client = connect(listener.local_addr(), config.clone(), "localhost");
        send(&mut client, GET).unwrap();
        claim(&mut inbox).respond(reply);
        assert_eq!(status(&mut client).unwrap(), 500);
    }
}
#[test]
fn review_queued_request_cannot_outlive_short_certificate() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let pki = Pki::new();
    let end = fs::read_to_string(pki.0.join("short.expiry"))
        .unwrap()
        .trim()
        .parse::<u64>()
        .unwrap();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("short", "short")]));
    let mut client = connect(
        listener.local_addr(),
        pki.client("backend", Some("short")),
        "localhost",
    );
    send(&mut client, GET).unwrap();
    claim(&mut inbox).respond(
        hyper::Response::builder()
            .status(204)
            .body(Vec::new())
            .unwrap(),
    );
    assert_eq!(status(&mut client).unwrap(), 204);
    let not_after = UNIX_EPOCH + Duration::from_secs(end);
    std::thread::sleep(
        not_after
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    );
    // A 100 proves admission of the head during the certificate's last valid second.
    send(&mut client, b"PUT / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/hal+json\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n").unwrap();
    assert_eq!(status(&mut client).unwrap(), 100);
    send(&mut client, b"{}").unwrap();
    std::thread::sleep(
        (not_after + Duration::from_millis(1120))
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    );
    assert!(inbox.try_recv().is_none());
    assert_eq!(status(&mut client).unwrap(), 403);
}

#[test]
fn admitted_requests_share_only_their_own_live_tls_connection() {
    let pki = Pki::new();
    let (listener, mut inbox) = pki.start(pki.trust("client", &[("cli", "cli")]));
    let config = pki.client("backend", Some("cli"));
    let mut first = connect(listener.local_addr(), Arc::clone(&config), "localhost");
    let mut second = connect(listener.local_addr(), config, "localhost");
    let mut issue = |client: &mut Client| {
        send(client, GET).unwrap();
        let request = claim(&mut inbox);
        assert_eq!(request.actor.as_str(), "cli");
        let connection = request.connection.clone();
        request.respond(
            hyper::Response::builder()
                .status(204)
                .body(Vec::new())
                .unwrap(),
        );
        assert_eq!(status(client).unwrap(), 204);
        connection
    };
    let initial = issue(&mut first);
    let renewed = issue(&mut first);
    let other = issue(&mut second);
    assert!(initial.same_connection(&renewed));
    assert!(!initial.same_connection(&other));
    assert!(initial.is_alive() && other.is_alive());
    drop(first);
    let deadline = Instant::now() + Duration::from_secs(3);
    while initial.is_alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!initial.is_alive() && !renewed.is_alive());
    assert!(other.is_alive());
}

#[test]
fn frontend_restart_reopens_control_and_status_at_the_same_station() {
    use rptadv_peer_support::https::{PublicRead, ReadBody, Response, StationIngress};
    use rptadv_station_ipc::service_uid;
    let pki = Pki::new();
    let path = pki.0.join("api.sock");
    let uid = service_uid();
    let trust = || pki.trust("client", &[("cli", "cli")]);
    let (worker, mut station) = StationIngress::bind(&path, uid, Arc::new(trust())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o660);
    assert!(StationIngress::bind(&path, uid, Arc::new(trust())).is_err());
    assert!(!worker.take_diagnostics().accept_unavailable());
    let start = |uid| {
        Listener::start(
            "127.0.0.1:0".parse().unwrap(),
            ServerIdentity::new(vec![pki.cert("server")], pki.key("server")),
            trust(),
            OriginPolicy::new(vec!["localhost".into()], vec![])
                .unwrap()
                .with_station(path.clone(), uid)
                .with_presenter(|target, read| {
                    assert_eq!(target.as_str(), "/health");
                    assert_eq!(read.revision, "first");
                    assert_eq!(read.inventory, json!({"mount":"/"}));
                    assert!(
                        matches!(read.body, ReadBody::Resource(body) if body==json!({"valid":true}))
                    );
                    Ok(Response::builder().status(204).body(Vec::new()).unwrap())
                }),
        )
        .unwrap()
    };
    let client = pki.client("backend", Some("cli"));
    for _ in 0..2 {
        let (api, mut local) = start(uid);
        assert!(api.responsive(Duration::from_secs(1)));
        let mut command = connect(api.local_addr(), client.clone(), "localhost");
        let mut subscription = connect(api.local_addr(), client.clone(), "localhost");
        send_status(&mut subscription, "localhost", "");
        let admitted = claim(&mut station);
        assert!(admitted.is_status_upgrade());
        assert!(!admitted.wants_projection());
        let (publisher, stream) =
            StatusStream::new("same-station".into(), vec![json!({"complete":true})], None);
        admitted.respond_status_stream(stream);
        let mut websocket = status_socket(subscription);
        assert_eq!(status_frame(&mut websocket)["type"], "snapshot");
        let mut connection = None;
        for n in 0..2 {
            send(&mut command, GET).unwrap();
            let request = claim(&mut station);
            assert_eq!(request.actor.as_str(), "cli");
            if let Some(last) = &connection {
                assert!(request.connection.same_connection(last));
            }
            connection = Some(request.connection.clone());
            assert!(request.wants_projection());
            if n == 0 {
                request.respond(
                    PublicRead {
                        revision: "first".to_owned(),
                        inventory: json!({"mount":"/"}),
                        body: ReadBody::Resource(json!({"valid":true})),
                    }
                    .into_response(),
                );
            } else {
                request.respond(Response::builder().status(204).body(Vec::new()).unwrap());
            }
            assert_eq!(status(&mut command).unwrap(), 204);
        }
        assert!(local.try_recv().is_none());
        drop(api);
        let limit = Instant::now() + Duration::from_secs(2);
        while publisher.is_open() || connection.as_ref().unwrap().is_alive() {
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(3));
        }
    }
    let (api, _inbox) = start(uid ^ 1);
    let mut client = connect(api.local_addr(), client, "localhost");
    send(&mut client, GET).unwrap();
    assert_eq!(status(&mut client).unwrap(), 503);
    assert!(station.try_recv().is_none());
    drop(worker);
    assert!(!path.exists());
}

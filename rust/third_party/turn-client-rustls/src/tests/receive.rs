use super::*;
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, UnixTime},
    ServerConfig, ServerConnection,
};
use turn_client_proto::stun::types::{
    attribute::{ErrorCode, Nonce, Realm},
    message::{Message, MessageWriteExt, MessageWriteVec},
    prelude::MessageWrite,
};

#[test]
fn received_records_for_another_socket_remain_with_their_owner() {
    let mut client = client();
    let local = client.local_addr();
    let remote = client.remote_addr();
    let other_local = SocketAddr::new(local.ip(), local.port() + 1);
    let incoming = Transmit::new(b"", client.transport(), remote, other_local);

    let TurnRecvRet::Ignored(returned) = with_trace(|| client.recv(incoming, Instant::ZERO)) else {
        panic!("a record addressed to another socket must remain with its owner");
    };
    assert_eq!(returned.transport, client.transport());
    assert_eq!((returned.from, returned.to), (remote, other_local));
    assert_eq!(returned.data, b"");
    assert!(client.poll_transmit(Instant::ZERO).is_some());
}

#[test]
fn processed_tls_preserves_typed_peer_icmp_and_keeps_ignored_plaintext_consumed() {
    let peer = "127.0.0.1:51001".parse().unwrap();
    let result: TurnRecvRet<&[u8]> = after_tls_recv(TurnRecvRet::PeerIcmp {
        transport: TransportType::Udp,
        peer,
        icmp_type: 3,
        icmp_code: 4,
        icmp_data: 1280,
    });
    let TurnRecvRet::PeerIcmp {
        transport,
        peer: reported_peer,
        icmp_type,
        icmp_code,
        icmp_data,
    } = result
    else {
        panic!("a typed ICMP result must be forwarded unchanged");
    };
    assert_eq!((transport, reported_peer), (TransportType::Udp, peer));
    assert_eq!((icmp_type, icmp_code, icmp_data), (3, 4, 1280));

    let client = client();
    let plaintext = Transmit::new(
        Vec::new(),
        client.transport(),
        client.remote_addr(),
        client.local_addr(),
    );
    let result: TurnRecvRet<&[u8]> = after_tls_recv(TurnRecvRet::Ignored(plaintext));
    assert!(matches!(result, TurnRecvRet::Handled));
}

#[test]
fn external_protocol_failure_retires_the_turn_allocation() {
    let mut client = client();
    assert!(client.poll_transmit(Instant::ZERO).is_some());
    client.protocol_error();

    assert!(matches!(
        client.poll_event(),
        Some(TurnEvent::AllocationCreateFailed(_))
    ));
    assert!(matches!(client.poll(Instant::ZERO), TurnPollRet::Closed));
    assert!(client.relayed_addresses().next().is_none());
}

#[test]
fn authenticated_tls_backpressure_retires_the_allocation_without_consuming_the_next_record() {
    let mut turn_client = signed_client();
    let mut server = fixture_server();
    let client_tls = &mut turn_client.sockets[0].tls;

    for _ in 0..8 {
        let mut outbound = Vec::new();
        client_tls.write_tls(&mut outbound).unwrap();
        absorb_records(&mut server, &outbound);
        let mut inbound = Vec::new();
        server.write_tls(&mut inbound).unwrap();
        absorb_records(client_tls, &inbound);
        if !client_tls.is_handshaking() && !server.is_handshaking() {
            break;
        }
    }
    assert!(!client_tls.is_handshaking());
    assert!(!server.is_handshaking());

    // Rustls 0.23.45 applies receive backpressure above 16 KiB of plaintext.
    // Preload native TLS buffers without letting TURN consume any application data.
    for size in [16 * 1024, 1024] {
        let mut records = Vec::new();
        server.writer().write_all(&vec![b'x'; size]).unwrap();
        server.write_tls(&mut records).unwrap();
        absorb_records(client_tls, &records);
    }
    assert_eq!(
        client_tls
            .process_new_packets()
            .unwrap()
            .plaintext_bytes_to_read(),
        17 * 1024
    );

    let mut records = Vec::new();
    server.writer().write_all(b"next TLS frame").unwrap();
    server.write_tls(&mut records).unwrap();
    let incoming = Transmit::new(
        records.as_slice(),
        turn_client.transport(),
        turn_client.remote_addr(),
        turn_client.local_addr(),
    );
    let TurnRecvRet::Ignored(returned) = with_trace(|| turn_client.recv(incoming, Instant::ZERO))
    else {
        panic!("TLS backpressure must leave the next authenticated record untouched");
    };
    assert_eq!(returned.data, records.as_slice());
    assert!(matches!(
        turn_client.poll_event(),
        Some(TurnEvent::AllocationCreateFailed(_))
    ));
}

#[test]
fn signed_control_link_carries_records_and_retires_after_reciprocal_close() {
    with_trace(|| {
        let mut client = signed_client();
        let mut server = fixture_server();
        let control = client.local_addr();
        let remote = client.remote_addr();
        let request = client
            .protocol
            .poll_transmit(Instant::ZERO)
            .expect("initial TURN allocation request");
        finish_wrapper_handshake(&mut client, &mut server, control);

        let plaintext = request.data.as_ref();
        let encrypted = send_prepared_request(&mut client, &request);
        assert_eq!((encrypted.from, encrypted.to), (control, remote));
        absorb_records(&mut server, &encrypted.data);
        let mut decoded = vec![0; plaintext.len()];
        server.reader().read_exact(&mut decoded).unwrap();
        assert_eq!(decoded, plaintext);

        // TURN starts with the ordinary realm and nonce challenge before authentication.
        let request = Message::from_bytes(&decoded).unwrap();
        let mut challenge = Message::builder_error(&request, MessageWriteVec::new());
        challenge
            .add_attribute(&Realm::new("fixture").unwrap())
            .unwrap();
        challenge
            .add_attribute(&Nonce::new("fixture").unwrap())
            .unwrap();
        challenge
            .add_attribute(&ErrorCode::builder(ErrorCode::UNAUTHORIZED).build().unwrap())
            .unwrap();
        server.writer().write_all(&challenge.finish()).unwrap();
        let records = server_records(&mut server);

        let udp = Transmit::new(records.as_slice(), TransportType::Udp, remote, control);
        let TurnRecvRet::Ignored(returned) = client.recv(udp, Instant::ZERO) else {
            panic!("UDP data for the same endpoint belongs to its transport");
        };
        assert_eq!(returned.data, records.as_slice());
        assert_eq!(returned.transport, TransportType::Udp);
        assert_eq!((returned.from, returned.to), (remote, control));
        assert!(matches!(
            receive_records(&mut client, control, &records),
            TurnRecvRet::Handled
        ));

        server.send_close_notify();
        let records = server_records(&mut server);
        assert!(matches!(
            receive_records(&mut client, control, &records),
            TurnRecvRet::Handled
        ));
        assert!(matches!(
            client.poll(Instant::ZERO),
            TurnPollRet::WaitUntil(at) if at == Instant::ZERO
        ));
        let reply = client
            .poll_transmit(Instant::ZERO)
            .expect("reciprocal TLS close_notify");
        assert_eq!((reply.from, reply.to), (control, remote));
        absorb_records(&mut server, reply.data.as_ref());
        assert!(server.process_new_packets().unwrap().peer_has_closed());
        assert!(matches!(
            client.poll(Instant::ZERO),
            TurnPollRet::TcpClose { local_addr, remote_addr }
                if local_addr == control && remote_addr == remote
        ));
        assert!(client.poll_transmit(Instant::ZERO).is_none());
        assert!(matches!(client.poll(Instant::ZERO), TurnPollRet::Closed));
    });
}

#[test]
fn polling_an_idle_secondary_signed_socket_preserves_the_control_route() {
    with_trace(|| {
        let mut client = signed_client();
        let mut control_server = fixture_server();
        let control = client.local_addr();
        let remote = client.remote_addr();
        let request = client
            .protocol
            .poll_transmit(Instant::ZERO)
            .expect("initial TURN allocation request");
        finish_wrapper_handshake(&mut client, &mut control_server, control);
        let tuple = Socket5Tuple {
            transport: TransportType::Tcp,
            from: control,
            to: remote,
        };
        let data = SocketAddr::new(control.ip(), control.port() + 1);
        client
            .pending_allocates
            .push((1, tuple, "127.0.0.1:52000".parse().unwrap()));
        client.attach_pending_socket(tuple, data);
        let mut data_server = fixture_server();
        let outgoing = client.poll_transmit(Instant::ZERO).unwrap();
        assert_eq!((outgoing.from, outgoing.to), (data, remote));
        assert!(client.poll_transmit(Instant::ZERO).is_none());
        absorb_records(&mut data_server, outgoing.data.as_ref());
        finish_wrapper_handshake(&mut client, &mut data_server, data);

        assert!(matches!(
            client.poll(Instant::ZERO),
            TurnPollRet::WaitUntil(_)
        ));
        assert_eq!(client.sockets.len(), 2);
        let outgoing = send_prepared_request(&mut client, &request);
        assert_eq!((outgoing.from, outgoing.to), (control, remote));
        absorb_records(&mut control_server, &outgoing.data);
        assert!(
            control_server
                .process_new_packets()
                .unwrap()
                .plaintext_bytes_to_read()
                > 0
        );
        assert_eq!(
            data_server
                .process_new_packets()
                .unwrap()
                .plaintext_bytes_to_read(),
            0
        );
    });
}

#[test]
fn polling_refused_primary_certificate_retires_the_allocation() {
    with_trace(|| {
        // The server presents the ordinary signed fixture leaf to a client with an empty trust store.
        let mut client = client();
        let mut server = fixture_server();
        let outgoing = client.poll_transmit(Instant::ZERO).unwrap();
        assert!(client.poll_transmit(Instant::ZERO).is_none());
        absorb_records(&mut server, outgoing.data.as_ref());
        let records = server_records(&mut server);
        let control = client.local_addr();
        assert!(matches!(
            receive_records(&mut client, control, &records),
            TurnRecvRet::Ignored(_)
        ));
        assert!(matches!(
            client.poll_event(),
            Some(TurnEvent::AllocationCreateFailed(_))
        ));
        assert!(matches!(client.poll(Instant::ZERO), TurnPollRet::Closed));
    });
}

fn send_prepared_request(
    client: &mut TurnClientRustls,
    request: &Transmit<Data<'static>>,
) -> Transmit<Vec<u8>> {
    client
        .send_prepared(Some(TransmitBuild::new(
            DelayedMessageOrChannelSend::Data(request.data.as_ref()),
            client.transport(),
            request.from,
            request.to,
        )))
        .unwrap()
        .expect("connected TLS socket sends a prepared request")
        .build()
}

fn finish_wrapper_handshake(
    client: &mut TurnClientRustls,
    server: &mut ServerConnection,
    local: SocketAddr,
) {
    let remote = client.remote_addr();
    for _ in 0..8 {
        if let Some(outgoing) = client.poll_transmit(Instant::ZERO) {
            assert_eq!((outgoing.from, outgoing.to), (local, remote));
            absorb_records(server, outgoing.data.as_ref());
        }
        let records = server_records(server);
        if !records.is_empty() {
            assert!(matches!(
                receive_records(client, local, &records),
                TurnRecvRet::Handled
            ));
        }
        let socket = client
            .sockets
            .iter()
            .find(|socket| socket.local_addr == local)
            .unwrap();
        if !socket.tls.is_handshaking() && !server.is_handshaking() {
            return;
        }
    }
    panic!("fixture TLS handshake did not finish");
}

fn server_records(server: &mut ServerConnection) -> Vec<u8> {
    let mut records = Vec::new();
    server.write_tls(&mut records).unwrap();
    records
}

fn receive_records<'a>(
    client: &mut TurnClientRustls,
    local: SocketAddr,
    records: &'a [u8],
) -> TurnRecvRet<&'a [u8]> {
    client.recv(
        Transmit::new(records, client.transport(), client.remote_addr(), local),
        Instant::ZERO,
    )
}

fn signed_client() -> TurnClientRustls {
    let mut turn_client = client();
    let clock = Arc::new(FixtureClock);
    let crypto = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(FIXTURE_CA).unwrap())
        .unwrap();
    turn_client.tls_config = Arc::new(
        ClientConfig::builder_with_details(crypto.clone(), clock.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    turn_client.sockets[0].tls = ClientConnection::new(
        turn_client.tls_config.clone(),
        turn_client.server_name.clone(),
    )
    .unwrap();
    turn_client
}

fn fixture_server() -> ServerConnection {
    let crypto = Arc::new(rustls::crypto::ring::default_provider());
    let clock = Arc::new(FixtureClock);
    let server_config = ServerConfig::builder_with_details(crypto, clock)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(FIXTURE_CERT).unwrap()],
            PrivateKeyDer::from_pem_slice(FIXTURE_KEY).unwrap(),
        )
        .unwrap();
    ServerConnection::new(Arc::new(server_config)).unwrap()
}

fn absorb_records<D>(tls: &mut rustls::ConnectionCommon<D>, mut records: &[u8]) {
    while !records.is_empty() {
        assert_ne!(tls.read_tls(&mut records).unwrap(), 0);
        tls.process_new_packets().unwrap();
    }
}

#[derive(Debug)]
struct FixtureClock;

impl rustls::time_provider::TimeProvider for FixtureClock {
    fn current_time(&self) -> Option<UnixTime> {
        // 2026-01-01 UTC, within the certified interval for this local fixture.
        Some(UnixTime::since_unix_epoch(Duration::from_secs(
            1_767_225_600,
        )))
    }
}

// These certificates are issued only for this in-memory localhost server.
// The synthetic private key is intentionally public and has no other use.
const FIXTURE_CA: &[u8] = b"-----BEGIN CERTIFICATE-----
MIIBVzCB/qADAgECAgkAn4f6rqwnUHEwCgYIKoZIzj0EAwIwHzEdMBsGA1UEAxMU
VFVSTiByZWNlaXZlIHRlc3QgQ0EwHhcNMjAwMTAxMDAwMDAwWhcNNDkwMTAxMDAw
MDAwWjAfMR0wGwYDVQQDExRUVVJOIHJlY2VpdmUgdGVzdCBDQTBZMBMGByqGSM49
AgEGCCqGSM49AwEHA0IABN657YZ9Yxzn9GW3pL9yX0mxz+gYNF30f3+mqSxKRZRj
BoHlVE1zlz/8UPWUzfenkednlXh/L4k7ouozcqPuSXyjIzAhMA8GA1UdEwEB/wQF
MAMBAf8wDgYDVR0PAQH/BAQDAgEGMAoGCCqGSM49BAMCA0gAMEUCIQC81wZt8jSb
IhVNyjyvm30PyQLHdmpylp/1SdcsK/POsAIgcluwj2U4zJAnGAhvyx68VKu0RZh8
9ur0hQ5NdMaOO7g=
-----END CERTIFICATE-----
";

const FIXTURE_CERT: &[u8] = b"-----BEGIN CERTIFICATE-----
MIIBbjCCAROgAwIBAgIBKjAKBggqhkjOPQQDAjAfMR0wGwYDVQQDExRUVVJOIHJl
Y2VpdmUgdGVzdCBDQTAeFw0yMDAxMDEwMDAwMDBaFw00OTAxMDEwMDAwMDBaMBQx
EjAQBgNVBAMTCWxvY2FsaG9zdDBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABAhO
nasrPjlwFcfyyLczXCZnMKnNrGYDnLOqMPA1LZ90MtBs8v5g3hxxF9EnZVp2WVuF
v1bCN42+MERWFZhBFrijSzBJMAwGA1UdEwEB/wQCMAAwDgYDVR0PAQH/BAQDAgeA
MBMGA1UdJQQMMAoGCCsGAQUFBwMBMBQGA1UdEQQNMAuCCWxvY2FsaG9zdDAKBggq
hkjOPQQDAgNJADBGAiEA8iE+wudk1VwdRlbvx6yrL+jRXgDZ/oScJIwuybCnAGUC
IQD5KqAzCRVcGyyZRmwv1Enhjm0tXQ+rfi5U/Sl/uJRwaA==
-----END CERTIFICATE-----
";

const FIXTURE_KEY: &[u8] = b"-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg7bMVo+hYHM9YcYqL
tgE0Anw+hMDeU4zKg/aT7UX7K3mhRANCAAQITp2rKz45cBXH8si3M1wmZzCpzaxm
A5yzqjDwNS2fdDLQbPL+YN4ccRfRJ2Vadllbhb9WwjeNvjBEVhWYQRa4
-----END PRIVATE KEY-----
";

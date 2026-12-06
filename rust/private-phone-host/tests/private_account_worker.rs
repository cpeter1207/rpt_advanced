//! Actual shared frontend participant against an independent UDP registrar and the selected native DSOs.
#[path = "support/sip_digest.rs"]
mod digest;
#[path = "support/sip_registrar.rs"]
mod registrar;
use rptadv_private_phone_host::{
    abi,
    phone::{AccountRow, PreparedAccount, Protocol},
    selection::{NativePaths, PhoneHost},
};
use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const PORT: [u8; 16] = [1; 16];
const ACCOUNT: [u8; 16] = [2; 16];

#[test]
fn shared_account_worker_requires_regack_and_withdraws_the_exact_authenticated_socket() {
    verify_registration(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(), None);
}

#[test]
fn an_unanswered_refresh_cannot_extend_an_authenticated_sip_binding() {
    verify_registration(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(), Some(4));
}

#[test]
fn shared_account_worker_registers_dials_and_withdraws_on_native_ipv6_loopback() {
    let server = match UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)) {
        Ok(server) => server,
        Err(error)
            if error.kind() == std::io::ErrorKind::AddrNotAvailable
                || error.raw_os_error() == Some(libc::EAFNOSUPPORT) =>
        {
            eprintln!("IPv6 loopback is unavailable: {error}");
            return;
        }
        Err(error) => panic!("IPv6 registrar bind failed: {error}"),
    };
    verify_registration(server, None);
}

fn verify_registration(server: UdpSocket, accepted_expires: Option<u16>) {
    server
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let remote = server.local_addr().unwrap();
    let authority = remote.ip().to_string();
    let path = |var: &str, default: &str| {
        std::env::var_os(var).map_or_else(|| PathBuf::from(default), PathBuf::from)
    };
    let owner = PhoneHost::new(
        NativePaths {
            sip: path("RPTADV_SIP_TEST_PROVIDER", "librptadv_sip_adapter.so.2"),
            jitter: path(
                "RPTADV_JITTER_TEST_PROVIDER",
                "librptadv_jitter_adapter.so.1",
            ),
            // A SIP-only candidate must never open an unrelated protocol.
            iax: "/does-not-exist/iax".into(),
            g711: "/does-not-exist/unused-iax-catalog".into(),
        },
        Arc::new(|_| panic!("unoffered incoming call")),
    );
    let account = |jitter_ms, credential: &[u8]| {
        PreparedAccount::copy(AccountRow {
            port_id: PORT,
            account_id: ACCOUNT,
            generation: 7,
            protocol: Protocol::Sip,
            server: &authority,
            port: remote.port(),
            username: "desk",
            credential,
            jitter_ms,
        })
        .unwrap()
    };
    let row = |jitter_ms| account(jitter_ms, b"fixture-only");
    let ticket = owner.prepare(vec![row([20, 40, 100])]).unwrap();
    assert!(owner.observe(&PORT, &ACCOUNT, 7).is_err());
    assert!(!owner.drive(ticket, false).unwrap());
    let mut input = [0; 8192];
    let (initial, source) = registrar::receive_register(&server, &mut input).unwrap();
    assert_eq!(source.is_ipv4(), remote.is_ipv4());
    if remote.is_ipv6() {
        assert_eq!(source.ip(), remote.ip());
    }
    // Sofia's wildcard IPv4 bind may use another local interface when sending to loopback.
    let mut local = source;
    local.set_port(0);
    UdpSocket::bind(local).expect("REGISTER source must be a local interface");
    assert!(owner.observe(&PORT, &ACCOUNT, 7).is_err());
    server
        .send_to(registrar::response(&initial, 401, true).as_bytes(), source)
        .unwrap();
    let (response, same_source) = registrar::receive_register(&server, &mut input).unwrap();
    assert_eq!(source, same_source);
    digest::check(registrar::header(&response, "Authorization"));
    let accepted_at = Instant::now();
    server
        .send_to(
            registrar::response_with_expiry(&response, 200, false, accepted_expires).as_bytes(),
            source,
        )
        .unwrap();
    let wait = |id| {
        let limit = Instant::now() + Duration::from_secs(4);
        while !owner.drive(id, false).unwrap() {
            assert!(
                Instant::now() < limit,
                "real account transition did not settle"
            );
            thread::sleep(Duration::from_millis(5));
        }
    };
    wait(ticket);
    assert_eq!(owner.observe(&PORT, &ACCOUNT, 7).unwrap(), 2);
    assert!(owner.observe(&[3; 16], &ACCOUNT, 7).is_err());
    assert!(owner.observe(&PORT, &ACCOUNT, 8).is_err());
    owner.release(ticket).unwrap();
    if let Some(seconds) = accepted_expires {
        let timeout = Duration::from_secs(u64::from(seconds) + 4);
        server.set_read_timeout(Some(timeout)).unwrap();
        let (refresh, same_source) = registrar::receive_register(&server, &mut input).unwrap();
        assert!(refresh.starts_with("REGISTER "));
        assert_eq!(same_source, source);
        assert_eq!(
            registrar::header(&refresh, "Call-ID"),
            registrar::header(&response, "Call-ID")
        );
        assert_ne!(
            registrar::header(&refresh, "CSeq"),
            registrar::header(&response, "CSeq")
        );
        assert_ne!(registrar::header(&refresh, "Expires"), "0");
        let deadline = Instant::now() + timeout;
        while owner.observe(&PORT, &ACCOUNT, 7).unwrap() == 2 {
            assert!(
                Instant::now() < deadline,
                "unanswered refresh prolonged the binding"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(accepted_at.elapsed() >= Duration::from_secs(u64::from(seconds)));
        assert!(matches!(
            owner.begin_dial(PORT, ACCOUNT, 7, "741"),
            Err(rptadv_private_phone_host::Error::Retired)
        ));
        // A belated success for the old refresh cannot reopen this registration.
        server
            .send_to(registrar::response(&refresh, 200, false).as_bytes(), source)
            .unwrap();
        loop {
            let state = owner.observe(&PORT, &ACCOUNT, 7).unwrap();
            if state == 0 {
                break;
            }
            assert_eq!(state, 3);
            assert!(
                Instant::now() < deadline,
                "registration shutdown did not finish"
            );
            server
                .set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            match registrar::receive_register(&server, &mut input) {
                Ok((request, from)) => {
                    assert_eq!(from, source);
                    assert!(request.starts_with("REGISTER "));
                    server
                        .send_to(registrar::response(&request, 200, false).as_bytes(), from)
                        .unwrap();
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(error) => panic!("registrar receive: {error}"),
            }
        }
        assert!(matches!(
            owner.begin_dial(PORT, ACCOUNT, 7, "741"),
            Err(rptadv_private_phone_host::Error::Retired)
        ));
        let remove = owner.prepare(vec![]).unwrap();
        wait(remove);
        owner.release(remove).unwrap();
        return;
    }
    assert!(
        owner
            .prepare(vec![account([20, 40, 100], b"other-fixture-secret")])
            .is_err()
    );
    assert_eq!(owner.observe(&PORT, &ACCOUNT, 7).unwrap(), 2);
    let retained = owner.prepare(vec![row([20, 40, 100])]).unwrap();
    wait(retained);
    owner.release(retained).unwrap();
    // A packet-buffer policy change has no registrar transaction. The independent
    // remote will acknowledge only the original contact and its final withdrawal.
    let changed = owner.prepare(vec![row([30, 85, 140])]).unwrap();
    wait(changed);
    assert_eq!(owner.observe(&PORT, &ACCOUNT, 7).unwrap(), 2);
    let limit = Instant::now() + Duration::from_secs(4);
    while !owner.drive(changed, true).unwrap() {
        assert!(
            Instant::now() < limit,
            "policy rollback waited on a spurious REGISTER"
        );
        thread::sleep(Duration::from_millis(5));
    }
    owner.release(changed).unwrap();
    assert_eq!(owner.observe(&PORT, &ACCOUNT, 7).unwrap(), 2);
    if remote.is_ipv6() {
        verify_ipv6_dialog(&owner, &server, source);
    }
    let withdraw = owner.prepare(vec![]).unwrap();
    assert!(!owner.drive(withdraw, false).unwrap());
    let (release, original) = registrar::receive_register(&server, &mut input).unwrap();
    assert_eq!(source, original);
    assert_eq!(registrar::header(&release, "Expires"), "0");
    server
        .send_to(registrar::response(&release, 200, false).as_bytes(), source)
        .unwrap();
    wait(withdraw);
    owner.release(withdraw).unwrap();
    assert!(owner.observe(&PORT, &ACCOUNT, 7).is_err());
    let limit = Instant::now() + Duration::from_secs(4);
    while !owner.stop().unwrap() {
        assert!(Instant::now() < limit);
        thread::sleep(Duration::from_millis(5));
    }
}

/// Complete a real SIP dialog and prove the negotiated IPv6 socket carries encoded audio.
fn verify_ipv6_dialog(owner: &PhoneHost, server: &UdpSocket, contact: SocketAddr) {
    use registrar::{header, receive_register, response};
    use webrtc_util::marshal::Unmarshal;

    let media = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    media
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut dial = owner.begin_dial(PORT, ACCOUNT, 7, "741").unwrap();
    assert!(dial.poll(owner).unwrap().is_none());
    let mut wire = [0; 8192];
    let (invite, source) = receive_register(server, &mut wire).unwrap();
    assert!(invite.starts_with("INVITE sip:741@"));
    assert_eq!(source, contact);
    assert!(invite.lines().any(|line| line == "c=IN IP6 ::1"));
    let offered_port: u16 = invite
        .lines()
        .find_map(|line| line.strip_prefix("m=audio "))
        .and_then(|media| media.split_whitespace().next())
        .unwrap()
        .parse()
        .unwrap();

    let answer = format!(
        concat!(
            "v=0\r\no=test 1 1 IN IP6 ::1\r\ns=private\r\nc=IN IP6 ::1\r\nt=0 0\r\n",
            "m=audio {} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=ptime:20\r\na=sendrecv\r\n"
        ),
        media.local_addr().unwrap().port()
    );
    let authority = server.local_addr().unwrap();
    let body = format!(
        "Contact: <sip:recipient@{authority}>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{answer}",
        answer.len()
    );
    let accepted = response(&invite, 200, false).replace("Content-Length: 0\r\n\r\n", &body);
    server.send_to(accepted.as_bytes(), contact).unwrap();
    let (ack, source) = receive_register(server, &mut wire).unwrap();
    assert!(ack.starts_with("ACK "));
    assert_eq!(source, contact);
    let dialog = header(&invite, "Call-ID");
    assert_eq!(header(&ack, "Call-ID"), dialog);

    let limit = Instant::now() + Duration::from_secs(4);
    let call = loop {
        if let Some(call) = dial.poll(owner).unwrap() {
            break call;
        }
        assert!(Instant::now() < limit, "IPv6 SIP answer did not settle");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(call.source(), authority);
    while !call.established() {
        assert!(Instant::now() < limit, "IPv6 SIP ACK did not settle");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(call.rate(), 8000);

    // A newly attached transport starts its own transmit epoch before encoding.
    call.reset_encoder().unwrap();
    let mut encoded = [0; 160];
    // SAFETY: the native result is an initialized scalar record.
    let mut result: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
    result.struct_size = std::mem::size_of_val(&result) as u32;
    assert_eq!(
        call.prepare(&[0.25; 160], &mut encoded, 0, &mut result)
            .unwrap(),
        0
    );
    assert_eq!(result.consumed_frames, 160);
    assert_eq!((result.packet_frames, result.encoded_bytes), (160, 160));
    let stamp = call.elapsed_ms().unwrap();
    let deadline = stamp.saturating_add(200);
    loop {
        assert!(Instant::now() < limit, "IPv6 RTP send did not settle");
        match call
            .send(&encoded, result.packet_frames, stamp, deadline)
            .unwrap()
        {
            0 => break,
            1 => thread::sleep(Duration::from_millis(5)),
            status => panic!("IPv6 RTP send failed: {status}"),
        }
    }
    let (length, source) = media.recv_from(&mut wire).unwrap();
    assert_eq!(
        source,
        SocketAddr::from((Ipv6Addr::LOCALHOST, offered_port))
    );
    let mut payload = &wire[..length];
    let rtp = rtp::header::Header::unmarshal(&mut payload).unwrap();
    assert_eq!(rtp.payload_type, 0);
    assert_eq!(payload, &encoded);

    drop(call);
    let (bye, source) = receive_register(server, &mut wire).unwrap();
    assert!(bye.starts_with("BYE "));
    assert_eq!(source, contact);
    assert_eq!(header(&bye, "Call-ID"), dialog);
    server
        .send_to(response(&bye, 200, false).as_bytes(), contact)
        .unwrap();
}

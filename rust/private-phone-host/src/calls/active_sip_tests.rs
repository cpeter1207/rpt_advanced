//! Exercise the selected account, one real SIP dialog and its negotiated RTP socket.
use super::{
    PrivateCall, Transport, abi,
    source_capture::{Audio, read},
    test_provider,
};
use crate::test_sip_registrar as registrar;
use crate::{
    Error,
    phone::{AccountRow, PreparedAccount, Protocol},
    selection::{NativePaths, PhoneHost},
};
use std::{
    ffi::c_void,
    net::{SocketAddr, UdpSocket},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

#[path = "../../tests/support/sip_digest.rs"]
mod digest;

fn drive(host: &PhoneHost, ticket: usize, reverse: bool) {
    let end = Instant::now() + Duration::from_secs(4);
    while !host.drive(ticket, reverse).unwrap() {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(2));
    }
}
fn sdp_request(socket: &UdpSocket, address: SocketAddr, method: &str, to: &str, body: &str) {
    transaction_request(socket, address, method, method, to, body);
}

fn transaction_request(
    socket: &UdpSocket,
    address: SocketAddr,
    method: &str,
    branch: &str,
    to: &str,
    body: &str,
) {
    let port = socket.local_addr().unwrap().port();
    let cseq = if method == "BYE" { 2 } else { 1 };
    let header = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    let packet = format!(
        "{method} sip:desk@{address} SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:{port};branch=z9hG4bK-policy-{branch};rport\r\nMax-Forwards: 70\r\nFrom: <sip:caller@fixture.invalid>;tag=policy\r\nTo: {to}\r\nCall-ID: policy@fixture.invalid\r\nCSeq: {cseq} {method}\r\nContact: <sip:caller@127.0.0.1:{port}>\r\n{header}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.send_to(packet.as_bytes(), address).unwrap();
}

/// Exercise the sink's documented pending and terminal reset receipts.
fn reject_source_reset(call: &PrivateCall) {
    #[derive(Default)]
    struct Offers {
        resets: usize,
        media: usize,
    }
    unsafe extern "C" fn reset(context: *mut c_void) -> i32 {
        let offers = unsafe { &mut *context.cast::<Offers>() };
        offers.resets += 1;
        if offers.resets == 1 { 1 } else { -1 }
    }
    unsafe extern "C" fn audio(
        context: *mut c_void,
        _: u64,
        _: *const f32,
        _: usize,
        _: u32,
        _: *const abi::rptadv_source_birth_v1,
    ) -> usize {
        unsafe { &mut *context.cast::<Offers>() }.media += 1;
        0
    }
    unsafe extern "C" fn gap(context: *mut c_void, _: u64, _: u32) -> u32 {
        unsafe { &mut *context.cast::<Offers>() }.media += 1;
        0
    }
    unsafe extern "C" fn digit(context: *mut c_void, _: u32) -> i32 {
        unsafe { &mut *context.cast::<Offers>() }.media += 1;
        0
    }

    let mut offers = Offers::default();
    let mut output = unsafe { std::mem::zeroed::<abi::rptadv_peer_source_result_v1>() };
    let mut sink = abi::rptadv_peer_source_sink_v1 {
        struct_size: std::mem::size_of::<abi::rptadv_peer_source_sink_v1>() as u32,
        abi_version: 1,
        context: std::ptr::from_mut(&mut offers).cast(),
        audio: None,
        gap: Some(gap),
        host_clock_epoch: call.generations().1,
        reference_now_ns: crate::frontend::monotonic_ns(),
        audio_timed: Some(audio),
        source_discontinuity: Some(reset),
        digit: Some(digit),
        source_adaptation: None,
    };
    // The borrowed sink and callbacks stay valid for each synchronous read.
    unsafe { call.read(0, &sink, &mut output) }.unwrap();
    assert_eq!((output.state, output.progress), (1, 2));
    assert_eq!((offers.resets, offers.media), (1, 0));
    assert!(call.established());

    sink.reference_now_ns = crate::frontend::monotonic_ns();
    assert_eq!(
        unsafe { call.read(0, &sink, &mut output) },
        Err(crate::Error::Retired)
    );
    assert_eq!((output.state, output.progress), (3, 0));
    assert_eq!((offers.resets, offers.media), (2, 0));
    assert_eq!(call.elapsed_ms(), Err(crate::Error::Retired));
}

fn sip_account(upstream: SocketAddr, jitter_ms: [u32; 3]) -> PreparedAccount {
    PreparedAccount::copy(AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation: 7,
        protocol: Protocol::Sip,
        server: "127.0.0.1",
        port: upstream.port(),
        username: "desk",
        credential: b"fixture-only",
        jitter_ms,
    })
    .unwrap()
}

fn register_sip(
    signaling: &UdpSocket,
    jitter_ms: [u32; 3],
    incoming: crate::selection::Incoming,
) -> (PhoneHost, SocketAddr) {
    signaling
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let upstream = signaling.local_addr().unwrap();
    let host = PhoneHost::new(
        NativePaths {
            sip: test_provider("RPTADV_SIP_TEST_PROVIDER", "librptadv_sip_adapter.so.2"),
            jitter: test_provider(
                "RPTADV_JITTER_TEST_PROVIDER",
                "librptadv_jitter_adapter.so.1",
            ),
            iax: "/absent/iax".into(),
            g711: "/absent/iax-codec".into(),
        },
        incoming,
    );
    let ticket = host
        .prepare(vec![sip_account(upstream, jitter_ms)])
        .unwrap();
    assert!(!host.drive(ticket, false).unwrap());
    let mut bytes = [0; 8192];
    let (first, contact) = registrar::receive_register(signaling, &mut bytes).unwrap();
    signaling
        .send_to(registrar::response(&first, 401, true).as_bytes(), contact)
        .unwrap();
    let (digest, source) = registrar::receive_register(signaling, &mut bytes).unwrap();
    assert_eq!(source, contact);
    digest::check(registrar::header(&digest, "Authorization"));
    signaling
        .send_to(registrar::response(&digest, 200, false).as_bytes(), source)
        .unwrap();
    drive(&host, ticket, false);
    host.release(ticket).unwrap();
    (host, contact)
}

#[test]
fn active_dialog_keeps_queued_rtp_pcm_and_private_identity_through_policy_edits() {
    let signaling = UdpSocket::bind("127.0.0.1:0").unwrap();
    let upstream = signaling.local_addr().unwrap();
    let rtp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let (host, contact) = register_sip(
        &signaling,
        [30, 85, 140],
        Arc::new(move |call| {
            assert!(tx.try_send(call).is_ok());
        }),
    );
    let row = |jitter_ms| sip_account(upstream, jitter_ms);
    let expect_rejected = |ticket| {
        assert_eq!(host.drive(ticket, false), Ok(false));
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            match host.drive(ticket, false) {
                Err(Error::Provider) => break,
                Ok(false) => assert!(Instant::now() < deadline, "SIP selection did not reject"),
                other => panic!("unexpected SIP selection result: {other:?}"),
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(host.release(ticket), Err(Error::Provider));
    };
    let mut bytes = [0; 8192];
    // Reverse an unsubmitted withdrawal while the registered owner is still live.
    let withdrawal = host.prepare(Vec::new()).unwrap();
    assert_eq!(host.stop(), Ok(false));
    assert_eq!(host.prepare(Vec::new()), Err(Error::Retired));
    assert_eq!(host.drive(withdrawal, true), Ok(true));
    host.release(withdrawal).unwrap();
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));
    assert_eq!(host.drive(withdrawal, false), Err(Error::Retired));

    let overlong = "1".repeat(65);
    for destination in ["", &overlong, "12A"] {
        let mut attempt = host.begin_dial([1; 16], [2; 16], 7, destination).unwrap();
        let until = Instant::now() + Duration::from_secs(4);
        loop {
            match attempt.poll(&host) {
                Err(Error::Input) => break,
                Ok(None) => {
                    assert!(Instant::now() < until);
                    thread::sleep(Duration::from_millis(2));
                }
                _ => panic!(
                    "invalid SIP destination returned an unexpected outcome: {destination:?}"
                ),
            }
        }
    }
    let timeout = signaling.read_timeout().unwrap();
    signaling
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let traffic = registrar::receive_with_keepalives(&signaling, &mut bytes, |_, source| {
        assert_eq!(source, contact);
        eprintln!("answered registrar OPTIONS while the inactive selection stayed quiet");
    });
    signaling.set_read_timeout(timeout).unwrap();
    match traffic {
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) => {}
        Ok((packet, _)) => panic!(
            "cancelled withdrawal or invalid destination reached the registrar: {}",
            packet.lines().next().unwrap_or_default()
        ),
        Err(error) => panic!("registrar quiet check failed: {error}"),
    }
    let body = format!(
        "v=0\r\no=test 1 1 IN IP4 127.0.0.1\r\ns=policy\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=ptime:20\r\na=sendrecv\r\n",
        rtp.local_addr().unwrap().port()
    );
    sdp_request(
        &signaling,
        contact,
        "INVITE",
        "<sip:desk@fixture.invalid>",
        &body,
    );
    let call = rx
        .recv_timeout(Duration::from_secs(4))
        .expect("authenticated INVITE");
    assert_eq!(call.source(), upstream);
    // No telephone-event payload was negotiated in this dialog's actual SDP.
    // The grouped frontend metadata must preserve the native receive mode.
    let mut info: crate::abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
    info.struct_size = std::mem::size_of_val(&info) as u32;
    assert_eq!(unsafe { crate::frontend::info(&call, &mut info) }, 0);
    assert_eq!(
        info.capabilities,
        51 | 64,
        "PCMU stream without telephone-event requires in-band digit admission"
    );
    let generations = call.generations();
    assert_eq!(generations.0, 7);
    call.answer_permit().answer().unwrap();
    let response = loop {
        let (message, remote) = registrar::receive_register(&signaling, &mut bytes).unwrap();
        assert_eq!(remote, contact);
        assert!(!message.starts_with("REGISTER "));
        if message.starts_with("SIP/2.0 200 ") {
            break message;
        }
    };
    let to = registrar::header(&response, "To").to_string();
    sdp_request(&signaling, contact, "ACK", &to, "");
    let media_port: u16 = response
        .lines()
        .find_map(|line| line.strip_prefix("m=audio "))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let timeline = Instant::now();
    while !call.established() {
        assert!(timeline.elapsed() < Duration::from_secs(4));
        thread::sleep(Duration::from_millis(2));
    }
    call.reset_encoder().unwrap();
    assert_eq!(call.send_digit(b'#'), Ok(-1));
    assert!(call.established());
    let observe = || {
        let Transport::Sip(sip) = &call.0 else {
            panic!("wrong transport")
        };
        sip.handle.shared.media.lock().unwrap().observe().unwrap()
    };
    let send = |sequence: u16| {
        let mut packet = [0x99_u8; 172];
        packet[0..2].copy_from_slice(&[0x80, 0]);
        packet[2..4].copy_from_slice(&sequence.to_be_bytes());
        packet[4..8].copy_from_slice(&(u32::from(sequence) * 160).to_be_bytes());
        packet[8..12].copy_from_slice(&0x4065_1001_u32.to_be_bytes());
        rtp.send_to(&packet, ("127.0.0.1", media_port)).unwrap();
    };
    let mut capture = Audio::default();
    for seq in 1..=4 {
        send(seq);
    }
    let end = Instant::now() + Duration::from_secs(1);
    while observe().jitter.queued_packets < 4 {
        read(&call, &mut capture).unwrap();
        assert!(
            Instant::now() < end,
            "actual RTP ingress did not queue four packets"
        );
        thread::sleep(Duration::from_millis(1));
    }
    let before = observe();
    assert_eq!(before.jitter.delay, 680);
    // The ordered 10 ms ceiling is shorter than one negotiated 20 ms PCMU packet.
    let refused = host.prepare(vec![row([10, 10, 10])]).unwrap();
    expect_rejected(refused);
    assert!(call.established());
    assert_eq!(call.generations(), generations);
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));
    let after_refusal = observe();
    assert_eq!(after_refusal.jitter.delay, before.jitter.delay);
    assert_eq!(
        after_refusal.jitter.queued_packets,
        before.jitter.queued_packets
    );
    assert_eq!(
        after_refusal.jitter.limit_resets,
        before.jitter.limit_resets
    );
    drive(&host, refused, true);
    host.release(refused).unwrap();

    let changed = host.prepare(vec![row([10, 20, 40])]).unwrap();
    drive(&host, changed, false);
    let after = observe();
    assert_eq!(after.jitter.queued_packets, before.jitter.queued_packets);
    assert_eq!(after.jitter.limit_resets, before.jitter.limit_resets);
    let paced = Instant::now();
    for seq in 5..=20 {
        send(seq);
        let due = paced + Duration::from_millis(u64::from(seq - 4) * 20);
        while Instant::now() < due {
            read(&call, &mut capture).unwrap();
            thread::sleep(Duration::from_millis(1));
        }
    }
    let forward = observe();
    assert!(
        forward.jitter.delay <= 320,
        "retained native delay {}",
        forward.jitter.delay
    );
    assert!(capture.qualified >= 8 * 160);
    assert_eq!(forward.jitter.limit_resets, before.jitter.limit_resets);
    assert_eq!(forward.jitter.overload_drops, before.jitter.overload_drops);
    let credited = capture.qualified;
    drive(&host, changed, true);
    host.release(changed).unwrap();
    assert_eq!(call.generations(), generations);
    assert!(call.established());
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7).unwrap(), 2);
    let before_loss = observe();
    let previous_concealed = capture.concealed;
    let previous_gaps = capture.gaps;
    for seq in 21..=31 {
        // Withhold exactly one packet after rollback. Keep RTP sequence, media
        // timestamp and source socket intact through subsequent genuine speech.
        if seq != 23 {
            send(seq);
        }
        let until = Instant::now() + Duration::from_millis(20);
        while Instant::now() < until {
            read(&call, &mut capture).unwrap();
            thread::sleep(Duration::from_millis(1));
        }
    }
    assert!(capture.qualified >= credited + 4 * 160);
    let final_state = observe();
    assert!(final_state.jitter.missing_span > before_loss.jitter.missing_span);
    let plc = final_state.native_plc_frames - before_loss.native_plc_frames;
    let fallback = final_state.fallback_frames - before_loss.fallback_frames;
    assert!(
        plc + fallback >= 160,
        "missing unit has no codec provenance"
    );
    assert_eq!(plc, (capture.concealed - previous_concealed) as u64);
    assert_eq!(fallback, u64::from(capture.gaps - previous_gaps));
    assert_eq!(capture.gaps as u64 + capture.concealed as u64, 160);
    assert_eq!(capture.original, capture.qualified);
    rtp.set_nonblocking(true).unwrap();
    assert_eq!(
        rtp.recv_from(&mut bytes).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "a call without telephone-event must not send an RTP digit"
    );
    assert_eq!(final_state.jitter.limit_resets, before.jitter.limit_resets);
    assert_eq!(
        final_state.jitter.overload_drops,
        before.jitter.overload_drops
    );
    eprintln!(
        "active SIP call {:?} queued {} delay {} -> {} original {} qualified {} concealed {} gaps {} discontinuities {} native PLC {}",
        generations,
        before.jitter.queued_packets,
        before.jitter.delay,
        forward.jitter.delay,
        capture.original,
        capture.qualified,
        capture.concealed,
        capture.gaps,
        capture.resets,
        final_state.native_plc_frames
    );
    // The selection owner must reject an unspecified registrar before displacing
    // the live route. Reverse the failed ticket while that same call is active.
    let invalid = PreparedAccount::copy(AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation: 8,
        protocol: Protocol::Sip,
        server: "0.0.0.0",
        port: upstream.port(),
        username: "desk",
        credential: b"fixture-only",
        jitter_ms: [30, 85, 140],
    })
    .unwrap();
    let invalid = host.prepare(vec![invalid]).unwrap();
    expect_rejected(invalid);
    assert_eq!(host.observe(&[1; 16], &[2; 16], 8), Err(Error::Retired));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));
    assert!(call.established());
    drive(&host, invalid, true);
    host.release(invalid).unwrap();
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));
    assert_eq!(call.generations(), generations);
    assert!(call.established());

    sdp_request(&signaling, contact, "BYE", &to, "");
    let end = Instant::now() + Duration::from_secs(4);
    while call.live() {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(2));
    }
    drop(call);
    withdraw_sip(&host, &signaling, contact);
}

fn withdraw_sip(host: &PhoneHost, signaling: &UdpSocket, contact: SocketAddr) {
    let mut bytes = [0; 8192];
    let withdraw = host.prepare(Vec::new()).unwrap();
    assert!(!host.drive(withdraw, false).unwrap());
    loop {
        let (message, remote) = registrar::receive_register(signaling, &mut bytes).unwrap();
        assert_eq!(remote, contact);
        if message.starts_with("REGISTER ") {
            assert_eq!(registrar::header(&message, "Expires"), "0");
            signaling
                .send_to(registrar::response(&message, 200, false).as_bytes(), remote)
                .unwrap();
            break;
        }
    }
    drive(host, withdraw, false);
    host.release(withdraw).unwrap();
    let end = Instant::now() + Duration::from_secs(4);
    while !host.stop().unwrap() {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn remote_cancel_before_answer_quiesces_only_the_offered_sip_call() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    unsafe extern "C" fn count(context: *mut c_void) -> i32 {
        // SAFETY: Each counter outlives its synchronous callback registration.
        unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
        0
    }

    let signaling = UdpSocket::bind("127.0.0.1:0").unwrap();
    let rtp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let (host, contact) = register_sip(
        &signaling,
        [20, 40, 100],
        Arc::new(move |call| {
            assert!(tx.try_send(call).is_ok(), "one pending incoming call");
        }),
    );
    let to = "<sip:desk@fixture.invalid>";
    let offer = format!(
        "v=0\r\no=t 1 1 IN IP4 127.0.0.1\r\ns=fixture\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\n",
        rtp.local_addr().unwrap().port()
    );
    sdp_request(&signaling, contact, "INVITE", to, &offer);
    let call = rx.recv_timeout(Duration::from_secs(4)).unwrap();
    let pending_answer = call.answer_permit();
    let original = AtomicUsize::new(0);
    let replacement = AtomicUsize::new(0);
    let attach = |counter: &AtomicUsize| unsafe {
        call.attach(count, std::ptr::from_ref(counter).cast_mut().cast())
    };
    let lease = attach(&original).unwrap();

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut wire = [0; 8192];
    let mut receive = || {
        signaling
            .set_read_timeout(Some(
                deadline.checked_duration_since(Instant::now()).unwrap(),
            ))
            .unwrap();
        let (reply, source) = registrar::receive_register(&signaling, &mut wire).unwrap();
        assert_eq!(source, contact);
        assert_eq!(
            registrar::header(&reply, "Call-ID"),
            "policy@fixture.invalid"
        );
        reply
    };
    let provisional = receive();
    assert!(provisional.starts_with("SIP/2.0 1"));
    assert_eq!(registrar::header(&provisional, "CSeq"), "1 INVITE");
    // CANCEL and the negative-final ACK use the original INVITE transaction branch.
    transaction_request(&signaling, contact, "CANCEL", "INVITE", to, "");
    let mut cancel_ok = false;
    let mut final_received = false;
    while !(cancel_ok && final_received) {
        let reply = receive();
        match registrar::header(&reply, "CSeq") {
            "1 CANCEL" => {
                assert!(reply.starts_with("SIP/2.0 200 "));
                cancel_ok = true;
            }
            "1 INVITE" if reply.starts_with("SIP/2.0 1") => {}
            "1 INVITE" => {
                assert!(
                    reply.starts_with("SIP/2.0 487 "),
                    "{}",
                    reply.lines().next().unwrap()
                );
                transaction_request(
                    &signaling,
                    contact,
                    "ACK",
                    "INVITE",
                    registrar::header(&reply, "To"),
                    "",
                );
                final_received = true;
            }
            other => panic!("unexpected cancelled transaction: {other}"),
        }
    }
    let end = Instant::now() + Duration::from_secs(4);
    while call.live() || original.load(Ordering::Relaxed) == 0 {
        assert!(
            Instant::now() < end,
            "caller cancellation did not reach the attached product owner"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(pending_answer.answer(), Err(Error::Retired));
    assert!(matches!(attach(&replacement), Err(Error::Retired)));
    drop(lease);
    assert_eq!(replacement.load(Ordering::Relaxed), 0);
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7).unwrap(), 2);
    drop(call);
    signaling
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    withdraw_sip(&host, &signaling, contact);
}

#[test]
fn changed_final_sip_media_retires_only_the_outgoing_dialog() {
    use registrar::{header, receive_register, response};

    let signaling = UdpSocket::bind("127.0.0.1:0").unwrap();
    let authority = signaling.local_addr().unwrap();
    let (host, contact) = register_sip(
        &signaling,
        [20, 40, 100],
        Arc::new(|_| panic!("unexpected incoming dialog")),
    );
    let early_media = UdpSocket::bind("127.0.0.1:0").unwrap();
    let final_media = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut wire = [0; 8192];
    let send_answer = |invite: &str, code, media: SocketAddr| {
        let family = if media.is_ipv4() { "IP4" } else { "IP6" };
        let ip = media.ip();
        let sdp = format!(
            "v=0\r\no=fixture 1 1 IN {family} {ip}\r\ns=private\r\nc=IN {family} {ip}\r\nt=0 0\r\nm=audio {} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=ptime:20\r\na=sendrecv\r\n",
            media.port(),
        );
        let reply = response(invite, code, false).replace(
            "Content-Length: 0\r\n\r\n",
            &format!(
                "Contact: <sip:recipient@{authority}>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
                sdp.len()
            ),
        );
        signaling.send_to(reply.as_bytes(), contact).unwrap();
    };
    let receive = |wire: &mut [u8], method: &str| {
        let (request, source) = receive_register(&signaling, wire).unwrap();
        assert_eq!(source, contact);
        assert!(
            request.starts_with(method),
            "unexpected SIP message: {}",
            request.lines().next().unwrap()
        );
        request
    };

    let mut rejected = host.begin_dial([1; 16], [2; 16], 7, "741").unwrap();
    assert!(rejected.poll(&host).unwrap().is_none());
    let invite = receive(&mut wire, "INVITE sip:741@");
    let rejected_id = header(&invite, "Call-ID");
    let port = invite
        .lines()
        .find_map(|line| line.strip_prefix("m=audio "))
        .and_then(|media| media.split_whitespace().next())
        .unwrap()
        .parse()
        .unwrap();

    send_answer(&invite, 183, early_media.local_addr().unwrap());
    let mut packet = [0x99; 172];
    packet[..2].copy_from_slice(&[0x80, 0]);
    packet[8..12].copy_from_slice(&74u32.to_be_bytes());
    let mut pcm = [0.0; 160];
    let start = Instant::now();
    for sequence in 1u16.. {
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "missing early RTP playout"
        );
        packet[2..4].copy_from_slice(&sequence.to_be_bytes());
        packet[4..8].copy_from_slice(&(u32::from(sequence) * 160).to_be_bytes());
        early_media.send_to(&packet, ("127.0.0.1", port)).unwrap();
        assert!(rejected.poll(&host).unwrap().is_none());
        // SAFETY: copy writes to the supplied PCM buffer for the duration of the call.
        let (_, _, frames, rate) = unsafe { rejected.progress.copy(pcm.as_mut_ptr(), pcm.len()) };
        if frames != 0 {
            assert_eq!(rate, 8_000);
            assert!(pcm[..frames].iter().any(|sample| *sample > 0.01));
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    send_answer(&invite, 200, final_media.local_addr().unwrap());
    assert_eq!(header(&receive(&mut wire, "ACK "), "Call-ID"), rejected_id);
    let bye = receive(&mut wire, "BYE ");
    assert_eq!(header(&bye, "Call-ID"), rejected_id);
    signaling
        .send_to(response(&bye, 200, false).as_bytes(), contact)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match rejected.poll(&host) {
            Err(Error::Retired) => break,
            Ok(None) => assert!(
                Instant::now() < deadline,
                "changed final answer was not retired"
            ),
            _ => panic!("changed final answer transferred the call"),
        }
        thread::sleep(Duration::from_millis(2));
    }
    // SAFETY: copy writes to the supplied PCM buffer for the duration of the call.
    let (ring, _, frames, _) = unsafe { rejected.progress.copy(pcm.as_mut_ptr(), pcm.len()) };
    assert_eq!((ring, frames), (0, 0));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));

    // A dual-stack upstream can offer media on a different address family.
    // This IPv4 offer cannot adopt it. Settle only that provisional dialog.
    let ipv6_media = SocketAddr::new(
        std::net::Ipv6Addr::LOCALHOST.into(),
        early_media.local_addr().unwrap().port(),
    );
    let mut incompatible = host.begin_dial([1; 16], [2; 16], 7, "743").unwrap();
    assert!(incompatible.poll(&host).unwrap().is_none());
    let offered = receive(&mut wire, "INVITE sip:743@");
    let incompatible_id = header(&offered, "Call-ID");
    assert_ne!(incompatible_id, rejected_id);
    assert!(offered.contains("c=IN IP4 127.0.0.1\r\n"));
    send_answer(&offered, 183, ipv6_media);
    let cancel = receive(&mut wire, "CANCEL ");
    assert_eq!(header(&cancel, "Call-ID"), incompatible_id);
    for (request, status) in [(&cancel, 200), (&offered, 487)] {
        signaling
            .send_to(response(request, status, false).as_bytes(), contact)
            .unwrap();
    }
    assert_eq!(
        header(&receive(&mut wire, "ACK "), "Call-ID"),
        incompatible_id
    );
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match incompatible.poll(&host) {
            Err(Error::Retired) => break,
            Ok(None) => assert!(
                Instant::now() < deadline,
                "incompatible provisional answer was not retired"
            ),
            _ => panic!("incompatible provisional answer transferred the call"),
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));

    let mut next = host.begin_dial([1; 16], [2; 16], 7, "742").unwrap();
    assert!(next.poll(&host).unwrap().is_none());
    let invite = receive(&mut wire, "INVITE sip:742@");
    let dialog = header(&invite, "Call-ID");
    assert_ne!(dialog, rejected_id);
    assert_ne!(dialog, incompatible_id);
    send_answer(&invite, 200, final_media.local_addr().unwrap());
    assert_eq!(header(&receive(&mut wire, "ACK "), "Call-ID"), dialog);
    let deadline = Instant::now() + Duration::from_secs(4);
    let call = loop {
        if let Some(call) = next.poll(&host).unwrap() {
            break call;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    };
    while !call.established() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(call.generations().0, 7);
    assert_eq!(call.source(), authority);
    assert_eq!(call.rate(), 8_000);
    drop(call);
    let bye = receive(&mut wire, "BYE ");
    assert_eq!(header(&bye, "Call-ID"), dialog);
    signaling
        .send_to(response(&bye, 200, false).as_bytes(), contact)
        .unwrap();
    withdraw_sip(&host, &signaling, contact);
}

/// Withhold the receipt consumer until the live reactor reports its actual full handoff.
#[test]
fn nine_dialog_callbacks_survive_full_handoff_and_quiesce() {
    use super::SipPhones;
    use crate::{JitterProvider, accounts::Route, sip_provider::Provider};
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::atomic::{AtomicUsize, Ordering},
    };

    fn wait(mut ready: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !ready() {
            assert!(Instant::now() < end, "private SIP fixture deadline");
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn request(
        socket: &UdpSocket,
        peer: SocketAddr,
        n: usize,
        method: &str,
        transaction: &str,
        to: &str,
        body: &str,
    ) {
        let local = socket.local_addr().unwrap();
        let seq = if method == "BYE" { 2 } else { 1 };
        let content = if body.is_empty() {
            ""
        } else {
            "Content-Type: application/sdp\r\n"
        };
        let message = format!(
            "{method} sip:desk@{peer} SIP/2.0\r\nVia: SIP/2.0/UDP {local};branch=z9hG4bK-{n}-{transaction};rport\r\nMax-Forwards: 70\r\nFrom: <sip:caller@fixture.invalid>;tag=caller-{n}\r\nTo: {to}\r\nCall-ID: {n}@fixture.invalid\r\nCSeq: {seq} {method}\r\nContact: <sip:caller@{local}>\r\n{content}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.send_to(message.as_bytes(), peer).unwrap();
    }
    unsafe extern "C" fn count(context: *mut c_void) -> i32 {
        // Each context points to a counter retained through callback detach.
        unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
        0
    }

    let provider_path = test_provider("RPTADV_SIP_TEST_PROVIDER", "librptadv_sip_adapter.so.2");
    let jitter_path = test_provider(
        "RPTADV_JITTER_TEST_PROVIDER",
        "librptadv_jitter_adapter.so.1",
    );
    let provider = unsafe { Provider::load(&provider_path) }.unwrap();
    let jitter = unsafe { JitterProvider::load(&jitter_path) }.unwrap();
    let mut phones = SipPhones::new(provider, jitter).unwrap();
    let deferred = Arc::clone(&phones.worker.client().handoff_deferred);
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let registrar = socket.local_addr().unwrap();
    let route = |address| {
        Arc::new(Route::new(Arc::new(sip_account(address, [20, 40, 100])), address).unwrap())
    };
    let selected = route(registrar);
    phones.select(std::slice::from_ref(&selected)).unwrap();
    let mut bytes = [0; 8192];
    let (first, peer) = registrar::receive_register(&socket, &mut bytes).unwrap();
    socket
        .send_to(registrar::response(&first, 401, true).as_bytes(), peer)
        .unwrap();
    let (auth, source) = registrar::receive_register(&socket, &mut bytes).unwrap();
    assert_eq!(source, peer);
    digest::check(registrar::header(&auth, "Authorization"));
    socket
        .send_to(registrar::response(&auth, 200, false).as_bytes(), peer)
        .unwrap();
    wait(|| {
        phones
            .observe()
            .unwrap()
            .1
            .iter()
            .any(|(_, state)| state.state == 2)
    });

    let media: Vec<_> = (0..10)
        .map(|_| UdpSocket::bind("127.0.0.1:0").unwrap())
        .collect();
    let offer = |n, rtp: &UdpSocket| {
        format!(
            "v=0\r\no=t {n} 1 IN IP4 127.0.0.1\r\ns=fixture\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=ptime:20\r\na=sendrecv\r\n",
            rtp.local_addr().unwrap().port()
        )
    };
    for (n, rtp) in media.iter().enumerate() {
        request(
            &socket,
            peer,
            n,
            "INVITE",
            "INVITE",
            "<sip:desk@fixture.invalid>",
            &offer(n, rtp),
        );
    }
    wait(|| deferred.load(Ordering::Acquire));
    // Selection errors must preserve the account owning the pending incoming calls.
    let other_registrar = UdpSocket::bind("127.0.0.1:0").unwrap();
    assert_eq!(
        phones.select(&[route(other_registrar.local_addr().unwrap())]),
        Err(Error::Input)
    );
    assert_eq!(
        phones.select(&[Arc::clone(&selected), Arc::clone(&selected)]),
        Err(Error::Input)
    );
    let account = selected.account.account_id().to_string();
    let port = selected.account.port_id().to_string();
    let other_port = uuid::Uuid::from_bytes([3; 16]).to_string();
    for (owner, generation) in [(&other_port, 7), (&port, 6)] {
        assert!(matches!(
            phones.originate(owner, &account, generation, "741"),
            Err(Error::Retired)
        ));
    }
    let mut calls = Vec::new();
    let mut unanswered = None;
    wait(|| {
        if let Some(call) = phones.incoming().unwrap() {
            assert_eq!(call.source(), registrar);
            assert_eq!(call.generations().0, 7);
            if calls.len() == 9 {
                unanswered = Some(call);
            } else {
                call.answer_permit().answer().unwrap();
                calls.push(call);
            }
        }
        unanswered.is_some()
    });
    assert_eq!(
        calls
            .iter()
            .map(|call| call.generations())
            .collect::<BTreeSet<_>>()
            .len(),
        9
    );
    let unanswered = unanswered.unwrap();
    assert!(unanswered.live());
    assert!(!unanswered.established());
    let declined_steps = AtomicUsize::new(0);
    let declined_lease =
        unsafe { unanswered.attach(count, std::ptr::from_ref(&declined_steps).cast_mut().cast()) }
            .unwrap();
    assert_eq!(declined_steps.load(Ordering::Relaxed), 0);
    drop(unanswered);
    // The local close must wake its product callback without a remote final ACK.
    wait(|| declined_steps.load(Ordering::Relaxed) > 0);
    drop(declined_lease);
    let stopped_decline = declined_steps.load(Ordering::Relaxed);

    let mut tags = BTreeMap::new();
    let mut declined = None;
    let end = Instant::now() + Duration::from_secs(5);
    while tags.len() != 9 || declined.is_none() {
        socket
            .set_read_timeout(Some(end.checked_duration_since(Instant::now()).unwrap()))
            .unwrap();
        let (reply, source) = registrar::receive_register(&socket, &mut bytes).unwrap();
        assert_eq!(source, peer);
        let rejected = reply.starts_with("SIP/2.0 480 ");
        if !rejected && !reply.starts_with("SIP/2.0 200 ") {
            continue;
        }
        assert_eq!(registrar::header(&reply, "CSeq"), "1 INVITE");
        let n = registrar::header(&reply, "Call-ID")
            .strip_suffix("@fixture.invalid")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        assert!(n < media.len());
        let to = registrar::header(&reply, "To");
        if rejected {
            assert!(declined.replace(n).is_none_or(|previous| previous == n));
            request(&socket, peer, n, "ACK", "INVITE", to, "");
        } else {
            request(&socket, peer, n, "ACK", "ACK", to, "");
            tags.insert(n, to.to_owned());
        }
    }
    assert!(!tags.contains_key(&declined.unwrap()));
    wait(|| calls.iter().all(|call| call.established()));

    let counters: Box<[AtomicUsize; 9]> = Box::new(std::array::from_fn(|_| AtomicUsize::new(0)));
    let mut leases = Vec::new();
    for (call, counter) in calls.iter().zip(counters.iter()) {
        leases.push(
            unsafe { call.attach(count, std::ptr::from_ref(counter).cast_mut().cast()) }.unwrap(),
        );
    }
    let competing = AtomicUsize::new(0);
    // SAFETY: Both attempts drop any returned registration before releasing the counter.
    let attach_again =
        || unsafe { calls[0].attach(count, std::ptr::from_ref(&competing).cast_mut().cast()) };
    assert!(matches!(attach_again(), Err(crate::Error::Retired)));
    let after_attempt = counters[0].load(Ordering::Relaxed);
    wait(|| {
        counters[0].load(Ordering::Relaxed) > after_attempt
            && counters
                .iter()
                .all(|counter| counter.load(Ordering::Relaxed) >= 2)
    });
    drop(leases);
    assert!(calls[0].established());
    assert!(matches!(attach_again(), Err(crate::Error::Retired)));
    let snapshot = || {
        counters
            .iter()
            .map(|c| c.load(Ordering::Relaxed))
            .collect::<Vec<_>>()
    };
    let stopped = snapshot();

    // Retiring one timed sink must leave the nine admitted dialogs intact.
    let rejected = media.len();
    let rejected_id = format!("{rejected}@fixture.invalid");
    let rejected_media = UdpSocket::bind("127.0.0.1:0").unwrap();
    request(
        &socket,
        peer,
        rejected,
        "INVITE",
        "INVITE",
        "<sip:desk@fixture.invalid>",
        &offer(rejected, &rejected_media),
    );
    let mut call = None;
    wait(|| {
        call = phones.incoming().unwrap();
        call.is_some()
    });
    let call = call.unwrap();
    call.answer_permit().answer().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        socket
            .set_read_timeout(Some(end.checked_duration_since(Instant::now()).unwrap()))
            .unwrap();
        let (reply, source) = registrar::receive_register(&socket, &mut bytes).unwrap();
        assert_eq!(source, peer);
        if reply.starts_with("SIP/2.0 200 ") && registrar::header(&reply, "Call-ID") == rejected_id
        {
            assert_eq!(registrar::header(&reply, "CSeq"), "1 INVITE");
            request(
                &socket,
                peer,
                rejected,
                "ACK",
                "ACK",
                registrar::header(&reply, "To"),
                "",
            );
            break;
        }
    }
    wait(|| call.established());
    reject_source_reset(&call);
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let (bye, source) = registrar::receive_register(&socket, &mut bytes).unwrap();
    assert_eq!(source, peer);
    assert!(bye.starts_with("BYE "));
    assert_eq!(registrar::header(&bye, "Call-ID"), rejected_id);
    socket
        .send_to(registrar::response(&bye, 200, false).as_bytes(), source)
        .unwrap();
    assert!(!call.live());
    assert!(calls.iter().all(PrivateCall::established));

    for (n, to) in tags {
        request(&socket, peer, n, "BYE", "BYE", &to, "");
    }
    let end = Instant::now() + Duration::from_secs(5);
    let mut byes = BTreeSet::new();
    while byes.len() != 9 {
        socket
            .set_read_timeout(Some(end.checked_duration_since(Instant::now()).unwrap()))
            .unwrap();
        let (reply, source) = registrar::receive_register(&socket, &mut bytes).unwrap();
        assert_eq!(source, peer);
        if reply.starts_with("SIP/2.0 200 ") && registrar::header(&reply, "CSeq") == "2 BYE" {
            let n = registrar::header(&reply, "Call-ID")
                .strip_suffix("@fixture.invalid")
                .unwrap()
                .parse::<usize>()
                .unwrap();
            assert!(n < media.len());
            assert_ne!(Some(n), declined);
            byes.insert(n);
        }
    }
    wait(|| calls.iter().all(|call| !call.live()));
    drop(calls);
    phones.select(&[]).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let (withdrawal, source) = registrar::receive_register(&socket, &mut bytes).unwrap();
    assert_eq!(source, peer);
    assert!(withdrawal.starts_with("REGISTER "));
    assert_eq!(registrar::header(&withdrawal, "Expires"), "0");
    socket
        .send_to(
            registrar::response(&withdrawal, 200, false).as_bytes(),
            peer,
        )
        .unwrap();
    wait(|| {
        let (ready, rows) = phones.observe().unwrap();
        ready && rows.is_empty()
    });
    phones.stop().unwrap();
    assert_eq!(snapshot(), stopped, "callback after synchronous detach");
    assert_eq!(declined_steps.load(Ordering::Relaxed), stopped_decline);
    assert_eq!(competing.load(Ordering::Relaxed), 0);
    eprintln!(
        "SIP_HOST_CAPACITY_CLOSED full=true established=9 callbacks=9 every_callback_repeated=true byes_200=9 detached_quiet=true withdrew=true joined=true"
    );
}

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

struct SipFixtureFrontend<const HANDLE_AVAILABLE: bool>;

unsafe impl<const HANDLE_AVAILABLE: bool> crate::frontend::Frontend
    for SipFixtureFrontend<HANDLE_AVAILABLE>
{
    unsafe fn host<'a>(context: *mut c_void) -> Option<&'a PhoneHost> {
        unsafe { context.cast::<PhoneHost>().as_ref() }
    }

    unsafe fn call<'a>(peer: *mut c_void) -> Option<&'a PrivateCall> {
        unsafe { peer.cast::<PrivateCall>().as_ref() }
    }

    fn wrap(call: PrivateCall) -> *mut c_void {
        if HANDLE_AVAILABLE {
            Box::into_raw(Box::new(call)).cast()
        } else {
            drop(call);
            std::ptr::null_mut()
        }
    }

    unsafe fn discard(peer: *mut c_void) {
        drop(unsafe { Box::from_raw(peer.cast::<PrivateCall>()) });
    }
}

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

fn sip_account(upstream: SocketAddr, jitter_ms: [u32; 3], generation: u64) -> PreparedAccount {
    PreparedAccount::copy(AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation,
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
        .prepare(vec![sip_account(upstream, jitter_ms, 7)])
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
    let row = |jitter_ms| sip_account(upstream, jitter_ms, 7);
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
    info.struct_size = std::mem::size_of_val(&info) as u32 - 1;
    assert_eq!(
        unsafe { crate::frontend::info(&call, std::ptr::null_mut()) },
        -1
    );
    assert_eq!(unsafe { crate::frontend::info(&call, &mut info) }, -1);
    assert_eq!(info.qso_generation, 0);
    info.struct_size = std::mem::size_of_val(&info) as u32;
    assert_eq!(unsafe { crate::frontend::info(&call, &mut info) }, 0);
    assert_eq!(
        info.capabilities,
        51 | 64,
        "PCMU stream without telephone-event requires in-band digit admission"
    );
    let generations = call.generations();
    assert_eq!(generations.0, 7);
    let mut admitted = None;
    crate::frontend::incoming::<SipFixtureFrontend<true>>(
        call,
        |request, peer| {
            assert!(!peer.is_null());
            assert_eq!(unsafe { (*request).protocol }, 3);
            0
        },
        |_, peer| {
            // The fixture takes the unique handle when it accepts the offered call.
            admitted = Some(*unsafe { Box::from_raw(peer.cast::<PrivateCall>()) });
            0
        },
    );
    let call = admitted.expect("the frontend must transfer the admitted call");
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
    assert_eq!(unsafe { crate::frontend::info(&call, &mut info) }, -1);
    assert_eq!(info.qso_generation, generations.1);
    drop(call);
    withdraw_sip(&host, &signaling, contact);
}

fn withdraw_sip(host: &PhoneHost, signaling: &UdpSocket, contact: SocketAddr) {
    withdraw_sip_before_ack(host, signaling, contact, || {});
}

fn withdraw_sip_before_ack(
    host: &PhoneHost,
    signaling: &UdpSocket,
    contact: SocketAddr,
    before_ack: impl FnOnce(),
) {
    let mut bytes = [0; 8192];
    let withdraw = host.prepare(Vec::new()).unwrap();
    assert!(!host.drive(withdraw, false).unwrap());
    loop {
        let (message, remote) = registrar::receive_register(signaling, &mut bytes).unwrap();
        assert_eq!(remote, contact);
        if message.starts_with("REGISTER ") {
            assert_eq!(registrar::header(&message, "Expires"), "0");
            before_ack();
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
    let retiring_answer = call.answer_permit();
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
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7).unwrap(), 2);
    signaling
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    withdraw_sip_before_ack(&host, &signaling, contact, || {
        // The native offer is terminal, but its callback still holds the call
        // slot and the unacknowledged withdrawal keeps its account retiring.
        assert_eq!(retiring_answer.answer(), Err(Error::Retired));
        drop(lease);
        assert_eq!(replacement.load(Ordering::Relaxed), 0);
        drop(call);
    });
}

#[test]
fn changed_final_sip_media_retires_only_the_outgoing_dialog() {
    use registrar::{header, receive_register, response};
    use std::{
        ptr,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    struct CompletingStep<'a> {
        call: &'a PrivateCall,
        steps: AtomicUsize,
        complete: AtomicBool,
    }

    unsafe extern "C" fn complete_call(context: *mut c_void) -> i32 {
        // SAFETY: The context and its call outlive the synchronously detached lease.
        let step = unsafe { &*context.cast::<CompletingStep<'_>>() };
        if step.steps.load(Ordering::Relaxed) == 0 && step.call.set_deadline(250_000_000).is_err() {
            return 0;
        }
        step.steps.fetch_add(1, Ordering::Release);
        i32::from(step.complete.load(Ordering::Acquire))
    }

    let signaling = UdpSocket::bind("127.0.0.1:0").unwrap();
    let authority = signaling.local_addr().unwrap();
    let (host, contact) = register_sip(
        &signaling,
        [20, 40, 100],
        Arc::new(|_| panic!("unexpected incoming dialog")),
    );
    let callbacks = crate::frontend::operations::<SipFixtureFrontend<true>>();
    let context = ptr::from_ref(&host).cast_mut().cast();
    let begin = |destination: &[u8]| {
        let mut pending = ptr::null_mut();
        let destination = abi::rptadv_peer_bytes_v1 {
            data: destination.as_ptr(),
            length: destination.len(),
        };
        // The returned handle owns one DialAttempt until the caller cancels it.
        assert_eq!(
            unsafe {
                callbacks.begin.unwrap()(
                    context,
                    [1; 16].as_ptr(),
                    [2; 16].as_ptr(),
                    7,
                    destination,
                    160,
                    &mut pending,
                )
            },
            0
        );
        assert!(!pending.is_null());
        // Use the same ownership guard as cancel, including when an assertion fails.
        unsafe { Box::from_raw(pending.cast::<crate::selection::DialAttempt>()) }
    };
    let poll = |attempt: &mut crate::selection::DialAttempt, progress| {
        let mut peer = ptr::null_mut();
        let status = unsafe {
            callbacks.poll.unwrap()(context, ptr::from_mut(attempt).cast(), progress, &mut peer)
        };
        let call = (!peer.is_null()).then(|| unsafe { Box::from_raw(peer.cast::<PrivateCall>()) });
        (status, call)
    };
    let early_media = UdpSocket::bind("127.0.0.1:0").unwrap();
    let final_media = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut wire = [0; 8192];
    let pcmu = (0, "PCMU/8000");
    let send_sdp_answer = |invite: &str, code, media: SocketAddr, (payload, format), direction| {
        let family = if media.is_ipv4() { "IP4" } else { "IP6" };
        let ip = media.ip();
        let sdp = format!(
            "v=0\r\no=fixture 1 1 IN {family} {ip}\r\ns=private\r\nc=IN {family} {ip}\r\nt=0 0\r\nm=audio {} RTP/AVP {payload}\r\na=rtpmap:{payload} {format}\r\na=ptime:20\r\na={direction}\r\n",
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
    let send_answer = |invite: &str, code, media, format| {
        send_sdp_answer(invite, code, media, format, "sendrecv");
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

    let play_early_pcmu = |attempt: &mut crate::selection::DialAttempt, invite: &str| {
        let port = invite
            .lines()
            .find_map(|line| line.strip_prefix("m=audio "))
            .and_then(|media| media.split_whitespace().next())
            .unwrap()
            .parse()
            .unwrap();
        let mut packet = [0x99; 172];
        packet[..2].copy_from_slice(&[0x80, 0]);
        packet[8..12].copy_from_slice(&74u32.to_be_bytes());
        let mut pcm = [0.0; 160];
        let mut progress = abi::rptadv_phone_progress_v1 {
            struct_size: size_of::<abi::rptadv_phone_progress_v1>() as u32,
            abi_version: 1,
            ringing: 0,
            final_status: 0,
            pcm: pcm.as_mut_ptr(),
            capacity: pcm.len(),
            frames: 0,
            sample_rate: 0,
            reserved: 0,
        };
        let start = Instant::now();
        for sequence in 1u16.. {
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "missing early RTP playout"
            );
            packet[2..4].copy_from_slice(&sequence.to_be_bytes());
            packet[4..8].copy_from_slice(&(u32::from(sequence) * 160).to_be_bytes());
            early_media.send_to(&packet, ("127.0.0.1", port)).unwrap();
            let (status, peer) = poll(attempt, &mut progress);
            assert_eq!(status, 1);
            assert!(peer.is_none());
            if progress.frames != 0 {
                assert_eq!(progress.sample_rate, 8_000);
                assert!(pcm[..progress.frames].iter().any(|sample| *sample > 0.01));
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
    };

    let mut rejected = begin(b"741");
    let (status, peer) = poll(&mut rejected, ptr::null_mut());
    assert_eq!(status, 1);
    assert!(peer.is_none());
    let invite = receive(&mut wire, "INVITE sip:741@");
    let rejected_id = header(&invite, "Call-ID");

    send_answer(&invite, 183, early_media.local_addr().unwrap(), pcmu);
    let mut pcm = [0.0; 160];
    // Header probes use the same complete descriptor and caller-owned PCM storage.
    let progress_size = size_of::<abi::rptadv_phone_progress_v1>() as u32;
    let mut progress: abi::rptadv_phone_progress_v1 = unsafe { std::mem::zeroed() };
    let unaligned = ptr::from_mut(&mut progress)
        .cast::<u8>()
        .wrapping_add(1)
        .cast();
    let (status, peer) = poll(&mut rejected, unaligned);
    assert_eq!(status, -1);
    assert!(peer.is_none());
    progress.capacity = pcm.len();
    progress.pcm = pcm.as_mut_ptr();
    for (size, version, reserved) in [
        (progress_size - 1, 1, 0),
        (progress_size, 2, 0),
        (progress_size, 1, 1),
    ] {
        progress.struct_size = size;
        progress.abi_version = version;
        progress.reserved = reserved;
        let (status, peer) = poll(&mut rejected, &mut progress);
        assert_eq!(status, -1);
        assert!(peer.is_none());
    }
    progress.reserved = 0;
    progress.pcm = ptr::null_mut();
    let (status, peer) = poll(&mut rejected, &mut progress);
    assert_eq!(status, -1);
    assert!(peer.is_none());
    progress.capacity = pcm.len() - 1;
    progress.pcm = pcm.as_mut_ptr().cast::<u8>().wrapping_add(1).cast();
    let (status, peer) = poll(&mut rejected, &mut progress);
    assert_eq!(status, -1);
    assert!(peer.is_none());
    progress.capacity = 0;
    progress.pcm = ptr::null_mut();
    let (status, peer) = poll(&mut rejected, &mut progress);
    assert_eq!(status, 1);
    assert!(peer.is_none());
    assert_eq!((progress.frames, progress.sample_rate), (0, 0));
    progress.capacity = pcm.len();
    progress.pcm = pcm.as_mut_ptr();
    play_early_pcmu(&mut rejected, &invite);

    send_answer(&invite, 200, final_media.local_addr().unwrap(), pcmu);
    assert_eq!(header(&receive(&mut wire, "ACK "), "Call-ID"), rejected_id);
    let bye = receive(&mut wire, "BYE ");
    assert_eq!(header(&bye, "Call-ID"), rejected_id);
    signaling
        .send_to(response(&bye, 200, false).as_bytes(), contact)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let (status, peer) = poll(&mut rejected, &mut progress);
        assert!(peer.is_none());
        match status {
            -1 => break,
            1 => assert!(
                Instant::now() < deadline,
                "changed final answer was not retired"
            ),
            _ => panic!("changed final answer transferred the call"),
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!((progress.ringing, progress.frames), (0, 0));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));

    let mut upgrade = begin(b"745");
    let (status, peer) = poll(&mut upgrade, ptr::null_mut());
    assert_eq!(status, 1);
    assert!(peer.is_none());
    let invite = receive(&mut wire, "INVITE sip:745@");
    let upgraded_id = header(&invite, "Call-ID");
    let endpoint = early_media.local_addr().unwrap();
    send_answer(&invite, 183, endpoint, pcmu);
    play_early_pcmu(&mut upgrade, &invite);
    send_answer(&invite, 200, endpoint, pcmu);
    assert_eq!(header(&receive(&mut wire, "ACK "), "Call-ID"), upgraded_id);

    let deadline = Instant::now() + Duration::from_secs(4);
    let upgraded = loop {
        let (status, peer) = poll(&mut upgrade, &mut progress);
        if let Some(call) = peer {
            assert_eq!(status, 0);
            assert_eq!((progress.ringing, progress.frames), (0, 0));
            break call;
        }
        assert_eq!(status, 1);
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    };
    while !upgraded.established() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(upgraded.source(), authority);
    assert_eq!(upgraded.generations().0, 7);
    assert_eq!(upgraded.rate(), 8_000);

    let completing = CompletingStep {
        call: &upgraded,
        steps: AtomicUsize::new(0),
        complete: AtomicBool::new(false),
    };
    // SAFETY: The step context is live until its callback registration is dropped below.
    let lease =
        unsafe { upgraded.attach(complete_call, ptr::from_ref(&completing).cast_mut().cast()) }
            .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    while completing.steps.load(Ordering::Acquire) < 2 {
        assert!(
            Instant::now() < deadline,
            "SIP owner did not schedule its deadline"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert!(upgraded.established());
    completing.complete.store(true, Ordering::Release);
    let bye = receive(&mut wire, "BYE ");
    assert_eq!(header(&bye, "Call-ID"), upgraded_id);
    assert!(!upgraded.live());
    signaling
        .send_to(response(&bye, 200, false).as_bytes(), contact)
        .unwrap();
    let stopped = completing.steps.load(Ordering::Acquire);
    drop(lease);
    assert_eq!(completing.steps.load(Ordering::Acquire), stopped);
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));

    // The IPv4 offer cannot adopt an IPv6 endpoint or negotiate receive-only media.
    let ipv6_media = SocketAddr::new(
        std::net::Ipv6Addr::LOCALHOST.into(),
        early_media.local_addr().unwrap().port(),
    );
    let incompatible_ids = [
        ("743", ipv6_media, "sendrecv"),
        ("746", early_media.local_addr().unwrap(), "recvonly"),
    ]
    .map(|(destination, media, direction)| {
        let mut incompatible = host.begin_dial([1; 16], [2; 16], 7, destination).unwrap();
        assert!(incompatible.poll(&host).unwrap().is_none());
        let offered = receive(&mut wire, &format!("INVITE sip:{destination}@"));
        let incompatible_id = header(&offered, "Call-ID");
        assert_ne!(incompatible_id, rejected_id);
        assert!(offered.contains("c=IN IP4 127.0.0.1\r\n"));
        send_sdp_answer(&offered, 183, media, pcmu, direction);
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
                    "incompatible provisional answer was not retired: {destination}"
                ),
                _ => panic!("incompatible provisional answer transferred the call"),
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));
        incompatible_id.to_owned()
    });
    assert_ne!(incompatible_ids[0], incompatible_ids[1]);

    let mut next = begin(b"742");
    let (status, peer) = poll(&mut next, ptr::null_mut());
    assert_eq!(status, 1);
    assert!(peer.is_none());
    let invite = receive(&mut wire, "INVITE sip:742@");
    let dialog = header(&invite, "Call-ID");
    assert_ne!(dialog, rejected_id);
    assert!(incompatible_ids.iter().all(|id| id.as_str() != dialog));
    send_answer(
        &invite,
        200,
        final_media.local_addr().unwrap(),
        (9, "G722/8000"),
    );
    assert_eq!(header(&receive(&mut wire, "ACK "), "Call-ID"), dialog);
    let deadline = Instant::now() + Duration::from_secs(4);
    let call = loop {
        let (status, peer) = poll(&mut next, &mut progress);
        if let Some(call) = peer {
            assert_eq!(status, 0);
            assert_eq!((progress.ringing, progress.frames), (0, 0));
            break call;
        }
        assert_eq!(status, 1);
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    };
    while !call.established() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(call.generations().0, 7);
    assert_eq!(call.source(), authority);
    assert_eq!(call.rate(), 16_000);
    // SAFETY: The caller initializes the size before the synchronous ABI writes
    // this otherwise zeroed, fully allocated result.
    let mut result: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
    result.struct_size = size_of::<abi::rptadv_codec_encode_result_v1>() as u32;
    let mut encoded = [0; 160];
    let samples = [0.25; 320];
    call.reset_encoder().unwrap();
    assert_eq!(
        unsafe {
            crate::frontend::prepare_audio(
                &call,
                samples.as_ptr(),
                samples.len(),
                encoded.as_mut_ptr(),
                encoded.len(),
                0,
                &mut result,
            )
        },
        0
    );
    assert_eq!(
        (
            result.consumed_frames,
            result.packet_frames,
            result.encoded_bytes
        ),
        (320, 320, 160)
    );
    assert_eq!(call.send(&encoded, 319, 0, 0), Ok(-1));
    assert_eq!(call.send(&encoded[..159], 320, 0, 0), Ok(-1));
    assert_eq!(call.answer_permit().answer(), Err(Error::Retired));
    let bye = receive(&mut wire, "BYE ");
    assert_eq!(header(&bye, "Call-ID"), dialog);
    signaling
        .send_to(response(&bye, 200, false).as_bytes(), contact)
        .unwrap();
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));
    drop(call);

    let declined = crate::frontend::operations::<SipFixtureFrontend<false>>()
        .poll
        .unwrap();
    let mut attempt = begin(b"744");
    let mut peer = ptr::null_mut();
    let drive_declined = |attempt: &mut crate::selection::DialAttempt, peer: &mut *mut c_void| unsafe {
        declined(
            context,
            ptr::from_mut(attempt).cast(),
            ptr::null_mut(),
            peer,
        )
    };
    assert_eq!(drive_declined(&mut attempt, &mut peer), 1);
    let invite = receive(&mut wire, "INVITE sip:744@");
    let refused = header(&invite, "Call-ID");
    send_answer(&invite, 200, final_media.local_addr().unwrap(), pcmu);
    assert_eq!(header(&receive(&mut wire, "ACK "), "Call-ID"), refused);
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let status = drive_declined(&mut attempt, &mut peer);
        assert!(peer.is_null());
        if status == -1 {
            break;
        }
        assert_eq!(status, 1);
        assert!(
            Instant::now() < deadline,
            "frontend never declined the answered call"
        );
        thread::sleep(Duration::from_millis(2));
    }
    let bye = receive(&mut wire, "BYE ");
    assert_eq!(header(&bye, "Call-ID"), refused);
    signaling
        .send_to(response(&bye, 200, false).as_bytes(), contact)
        .unwrap();
    assert_eq!(host.observe(&[1; 16], &[2; 16], 7), Ok(2));
    withdraw_sip(&host, &signaling, contact);
}

/// Withhold the receipt consumer until the live reactor reports its actual full handoff.
#[test]
fn nine_dialog_callbacks_survive_full_handoff_and_quiesce() {
    use super::SipPhones;
    use crate::{JitterProvider, accounts::Route, sip_provider::Provider};
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    #[derive(Default)]
    struct DeclinedStep {
        lease: Mutex<Option<super::Registration>>,
        steps: AtomicUsize,
    }

    unsafe extern "C" fn detach_declined(context: *mut c_void) -> i32 {
        // SAFETY: This context outlives the owning reactor and its callback.
        let step = unsafe { &*context.cast::<DeclinedStep>() };
        let lease = step.lease.lock().unwrap().take();
        drop(lease);
        step.steps.fetch_add(1, Ordering::Release);
        0
    }

    struct StopSibling<'a> {
        steps: &'a AtomicUsize,
        sibling_steps: &'a AtomicUsize,
        sibling: Mutex<Option<super::Registration>>,
        sibling_final_steps: AtomicUsize,
    }

    unsafe extern "C" fn count_and_stop_sibling(context: *mut c_void) -> i32 {
        // SAFETY: The callback and both counters live through reactor shutdown.
        let step = unsafe { &*context.cast::<StopSibling<'_>>() };
        let sibling = step.sibling.lock().unwrap().take();
        if let Some(sibling) = sibling {
            drop(sibling);
            step.sibling_final_steps.store(
                step.sibling_steps.load(Ordering::Relaxed),
                Ordering::Release,
            );
        }
        step.steps.fetch_add(1, Ordering::Relaxed);
        0
    }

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
    // Keep the context alive until the reactor has stopped, including on unwind.
    let declined_step = DeclinedStep::default();
    let counters: Box<[AtomicUsize; 9]> = Box::new(std::array::from_fn(|_| AtomicUsize::new(0)));
    let stop_sibling = StopSibling {
        steps: &counters[0],
        sibling_steps: &counters[1],
        sibling: Mutex::new(None),
        sibling_final_steps: AtomicUsize::new(0),
    };
    let mut phones = SipPhones::new(provider, jitter).unwrap();
    let deferred = Arc::clone(&phones.worker.client().handoff_deferred);
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let registrar = socket.local_addr().unwrap();
    let route = |address, generation| {
        let account = sip_account(address, [20, 40, 100], generation);
        Arc::new(Route::new(Arc::new(account), address).unwrap())
    };
    let iax = super::echo_account_generation(registrar.port(), 7, [20, 40, 100]);
    let iax = Arc::new(Route::new(Arc::new(iax), registrar).unwrap());
    assert_eq!(phones.select(&[iax]), Err(Error::Input));
    let register = |socket: &UdpSocket, bytes: &mut [u8]| {
        let (first, peer) = registrar::receive_register(socket, bytes).unwrap();
        socket
            .send_to(registrar::response(&first, 401, true).as_bytes(), peer)
            .unwrap();
        let (auth, source) = registrar::receive_register(socket, bytes).unwrap();
        assert_eq!(source, peer);
        digest::check(registrar::header(&auth, "Authorization"));
        socket
            .send_to(registrar::response(&auth, 200, false).as_bytes(), peer)
            .unwrap();
        peer
    };
    let registered = |phones: &SipPhones, generation| {
        let (ready, rows) = phones.observe().unwrap();
        ready && rows.len() == 1 && rows[0].1.generation == generation && rows[0].1.state == 2
    };
    let previous_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let previous_registrar = previous_socket.local_addr().unwrap();
    previous_socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let previous = route(previous_registrar, 7);
    let selected = route(registrar, 8);
    phones.select(std::slice::from_ref(&previous)).unwrap();
    let mut bytes = [0; 8192];
    let previous_peer = register(&previous_socket, &mut bytes);
    wait(|| registered(&phones, 7));

    let media: Vec<_> = (0..10)
        .map(|_| UdpSocket::bind("127.0.0.1:0").unwrap())
        .collect();
    let offer = |n, rtp: &UdpSocket| {
        format!(
            "v=0\r\no=t {n} 1 IN IP4 127.0.0.1\r\ns=fixture\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=ptime:20\r\na=sendrecv\r\n",
            rtp.local_addr().unwrap().port()
        )
    };
    let send_offers = |socket: &UdpSocket, peer, start| {
        for (n, rtp) in (start..).zip(&media) {
            request(
                socket,
                peer,
                n,
                "INVITE",
                "INVITE",
                "<sip:desk@fixture.invalid>",
                &offer(n, rtp),
            );
        }
    };

    let previous_ids = media.len() + 1..2 * media.len() + 1;
    send_offers(&previous_socket, previous_peer, previous_ids.start);
    wait(|| deferred.load(Ordering::Acquire));
    // Replace the account while its admitted receipts still occupy the foreground queue.
    phones.select(std::slice::from_ref(&selected)).unwrap();
    for _ in 0..8 {
        assert!(matches!(phones.incoming(), Err(Error::Retired)));
    }
    assert!(matches!(phones.incoming(), Ok(None)));

    let mut withdrew = false;
    let mut refused = BTreeSet::new();
    let end = Instant::now() + Duration::from_secs(5);
    while !withdrew || refused.len() != media.len() {
        previous_socket
            .set_read_timeout(Some(end.checked_duration_since(Instant::now()).unwrap()))
            .unwrap();
        let (packet, source) = registrar::receive_register(&previous_socket, &mut bytes).unwrap();
        assert_eq!(source, previous_peer);
        if packet.starts_with("REGISTER ") {
            assert_eq!(registrar::header(&packet, "Expires"), "0");
            previous_socket
                .send_to(registrar::response(&packet, 200, false).as_bytes(), source)
                .unwrap();
            withdrew = true;
        } else if packet.starts_with("SIP/2.0 480 ") {
            assert_eq!(registrar::header(&packet, "CSeq"), "1 INVITE");
            let n = registrar::header(&packet, "Call-ID")
                .strip_suffix("@fixture.invalid")
                .unwrap()
                .parse::<usize>()
                .unwrap();
            assert!(previous_ids.contains(&n));
            request(
                &previous_socket,
                previous_peer,
                n,
                "ACK",
                "INVITE",
                registrar::header(&packet, "To"),
                "",
            );
            refused.insert(n);
        } else {
            assert!(packet.starts_with("SIP/2.0 1"));
        }
    }

    let peer = register(&socket, &mut bytes);
    wait(|| registered(&phones, 8));
    deferred.store(false, Ordering::Release);
    send_offers(&socket, peer, 0);
    wait(|| deferred.load(Ordering::Acquire));
    // Selection errors must preserve the account owning the pending incoming calls.
    assert_eq!(
        phones.select(&[route(previous_registrar, 8)]),
        Err(Error::Input)
    );
    assert_eq!(
        phones.select(&[Arc::clone(&selected), Arc::clone(&selected)]),
        Err(Error::Input)
    );
    let account = selected.account.account_id().to_string();
    let port = selected.account.port_id().to_string();
    let other_port = uuid::Uuid::from_bytes([3; 16]).to_string();
    for (owner, generation) in [(&other_port, 8), (&port, 7)] {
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
            assert_eq!(call.generations().0, 8);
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
    // SAFETY: The context was created before the reactor and lives through its shutdown.
    let declined_lease = unsafe {
        unanswered.attach(
            detach_declined,
            std::ptr::from_ref(&declined_step).cast_mut().cast(),
        )
    }
    .unwrap();
    *declined_step.lease.lock().unwrap() = Some(declined_lease);
    assert_eq!(declined_step.steps.load(Ordering::Relaxed), 0);
    // A frontend that cannot retain the handle must close the offer before admission.
    crate::frontend::incoming::<SipFixtureFrontend<false>>(
        unanswered,
        |_, _| panic!("missing handle cannot be authorized"),
        |_, _| panic!("missing handle cannot be adopted"),
    );
    // The declined call can stop its own callback without waiting on its reactor.
    wait(|| declined_step.steps.load(Ordering::Acquire) > 0);
    assert!(declined_step.lease.lock().unwrap().is_none());
    let stopped_decline = declined_step.steps.load(Ordering::Relaxed);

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

    // The first two call tokens are inspected in that order in the same service batch.
    calls.sort_unstable_by_key(|call| call.generations().1);
    // SAFETY: The context was created before the reactor and lives through its shutdown.
    let first_lease = unsafe {
        calls[0].attach(
            count_and_stop_sibling,
            std::ptr::from_ref(&stop_sibling).cast_mut().cast(),
        )
    }
    .unwrap();
    let mut leases = Vec::new();
    for (call, counter) in calls[1..].iter().zip(&counters[1..]) {
        leases.push(
            unsafe { call.attach(count, std::ptr::from_ref(counter).cast_mut().cast()) }.unwrap(),
        );
    }
    let competing = AtomicUsize::new(0);
    // SAFETY: Both attempts drop any returned registration before releasing the counter.
    let attach_again =
        || unsafe { calls[0].attach(count, std::ptr::from_ref(&competing).cast_mut().cast()) };
    assert!(matches!(attach_again(), Err(crate::Error::Retired)));
    calls[0].set_deadline(0).unwrap();
    let after_attempt = counters[0].load(Ordering::Relaxed);
    wait(|| {
        counters[0].load(Ordering::Relaxed) > after_attempt + 1
            && counters
                .iter()
                .all(|counter| counter.load(Ordering::Relaxed) >= 2)
    });
    calls[0].set_deadline(u64::MAX).unwrap();

    // Stopping the next callback on its owner must also skip its already queued turn.
    *stop_sibling.sibling.lock().unwrap() = Some(leases.remove(0));
    wait(|| stop_sibling.sibling_final_steps.load(Ordering::Acquire) > 0);
    let sibling_final_steps = stop_sibling.sibling_final_steps.load(Ordering::Acquire);
    let running = counters[0].load(Ordering::Relaxed);
    wait(|| counters[0].load(Ordering::Relaxed) > running);
    assert_eq!(counters[1].load(Ordering::Relaxed), sibling_final_steps);
    assert!(calls[1].established());

    drop(first_lease);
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
    assert_eq!(declined_step.steps.load(Ordering::Relaxed), stopped_decline);
    assert_eq!(competing.load(Ordering::Relaxed), 0);
    eprintln!(
        "SIP_HOST_CAPACITY_CLOSED full=true established=9 callbacks=9 every_callback_repeated=true byes_200=9 detached_quiet=true withdrew=true joined=true"
    );
}

#[test]
fn a_positive_product_refusal_returns_the_offer_to_the_frontend() {
    use crate::{calls::Admission, gateway_pcm::tests};

    let (mut worker, input, _peer, _output) = tests::pair();
    let gate = Arc::new(Admission::default());
    let call = PrivateCall::gateway(
        &tests::account(1, Protocol::Sip),
        1,
        "127.0.0.1:5060".parse().unwrap(),
        input,
        &mut worker,
        0,
        Some(Arc::clone(&gate)),
    )
    .unwrap();
    let mut offered = false;
    crate::frontend::incoming::<SipFixtureFrontend<true>>(
        call,
        |_, _| 0,
        |_, peer| {
            assert!(!peer.is_null());
            offered = true;
            1
        },
    );
    assert!(offered);
    assert!(!gate.requested());
    assert_eq!(Arc::strong_count(&gate), 1);
}

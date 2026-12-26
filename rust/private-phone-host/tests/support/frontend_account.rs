//! Exercise the table supplied by an actual frontend against an independent UDP registrar.
#[path = "sip_digest.rs"]
mod digest;
#[path = "sip_registrar.rs"]
pub(crate) mod registrar;
use rptadv_private_phone_host::abi;
use std::{
    ffi::c_void,
    mem::size_of,
    net::{SocketAddr, UdpSocket},
    ptr, thread,
    time::{Duration, Instant},
};

pub(crate) unsafe fn register(context: *mut c_void, raw: *const abi::rptadv_phone_provider_v2) {
    unsafe { while_registered(context, raw, |_, _| {}) }
}

pub(crate) unsafe fn while_registered(
    context: *mut c_void,
    raw: *const abi::rptadv_phone_provider_v2,
    checkpoint: impl FnOnce(&UdpSocket, std::net::SocketAddr),
) {
    assert!(!raw.is_null());
    let group = unsafe { &*raw };
    assert_eq!(group.abi_version, 2);
    assert!(group.struct_size as usize >= size_of::<abi::rptadv_phone_provider_v2>());
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let bytes = |text: &'static [u8]| abi::rptadv_peer_bytes_v1 {
        data: text.as_ptr(),
        length: text.len(),
    };
    let mut account = abi::rptadv_phone_account_v1 {
        struct_size: size_of::<abi::rptadv_phone_account_v1>() as u32,
        abi_version: 1,
        port_uuid: [1; 16],
        account_uuid: [2; 16],
        generation: 7,
        protocol: 1,
        port: u32::from(server.local_addr().unwrap().port()),
        server: bytes(b"127.0.0.1"),
        username: bytes(b"desk"),
        credential: bytes(b"fixture-only"),
        jitter_minimum_ms: 20,
        jitter_initial_ms: 40,
        jitter_maximum_ms: 100,
        reserved: 0,
    };
    let prepare = |rows: &[abi::rptadv_phone_account_v1]| {
        let mut token = ptr::null_mut();
        assert_eq!(
            unsafe { group.prepare.unwrap()(context, rows.as_ptr(), rows.len(), &mut token) },
            0
        );
        assert!(!token.is_null());
        token
    };
    let wait = |token, reverse: bool| {
        let drive = if reverse { group.restore } else { group.apply }.unwrap();
        let limit = Instant::now() + Duration::from_secs(4);
        loop {
            match unsafe { drive(context, token) } {
                0 => break,
                1 => assert!(Instant::now() < limit),
                state => panic!("native transition {state}"),
            }
            thread::sleep(Duration::from_millis(4));
        }
    };
    let observe = || {
        let mut out = abi::rptadv_phone_account_status_v1 {
            struct_size: size_of::<abi::rptadv_phone_account_status_v1>() as u32,
            abi_version: 1,
            generation: 0,
            state: 0,
            reserved: 0,
        };
        let rc = unsafe {
            group.observe.unwrap()(context, [1u8; 16].as_ptr(), [2u8; 16].as_ptr(), 7, &mut out)
        };
        (rc, out.state, out.generation)
    };
    let token = prepare(std::slice::from_ref(&account));
    assert_ne!(observe(), (0, 2, 7));
    assert_eq!(unsafe { group.apply.unwrap()(context, token) }, 1);
    let mut buf = [0; 8192];
    let (first, from) = registrar::receive_register(&server, &mut buf).unwrap();
    server
        .send_to(registrar::response(&first, 401, true).as_bytes(), from)
        .unwrap();
    let (second, source) = registrar::receive_register(&server, &mut buf).unwrap();
    assert_eq!(source, from);
    digest::check(registrar::header(&second, "Authorization"));
    let accepted = registrar::response(&second, 200, false);
    server.send_to(accepted.as_bytes(), source).unwrap();
    wait(token, false);
    assert_eq!(unsafe { group.release.unwrap()(context, token) }, 0);
    assert_eq!(observe(), (0, 2, 7));
    checkpoint(&server, source);
    account.jitter_initial_ms = 85;
    let changed = prepare(std::slice::from_ref(&account));
    wait(changed, false);
    wait(changed, true);
    assert_eq!(unsafe { group.release.unwrap()(context, changed) }, 0);
    assert_eq!(observe(), (0, 2, 7));
    let withdraw = prepare(&[]);
    assert_eq!(unsafe { group.apply.unwrap()(context, withdraw) }, 1);
    let deadline = Instant::now() + Duration::from_secs(4);
    let last = loop {
        let remaining = deadline.checked_duration_since(Instant::now()).unwrap();
        server.set_read_timeout(Some(remaining)).unwrap();
        let (request, owner) = registrar::receive_register(&server, &mut buf).unwrap();
        assert_eq!(owner, from);
        assert!(request.starts_with("REGISTER "));
        if registrar::header(&request, "Expires") == "0" {
            break request;
        }
        // A retransmission of the authenticated REGISTER can already be queued.
        assert_eq!(
            request, second,
            "unexpected new registration during withdrawal"
        );
        server.send_to(accepted.as_bytes(), owner).unwrap();
    };
    assert_eq!(
        registrar::header(&last, "Call-ID"),
        registrar::header(&second, "Call-ID")
    );
    let cseq = |request: &str| {
        let (sequence, method) = registrar::header(request, "CSeq").split_once(' ').unwrap();
        assert_eq!(method, "REGISTER");
        sequence.parse::<u32>().unwrap()
    };
    assert!(cseq(&last) > cseq(&second));
    server
        .send_to(registrar::response(&last, 200, false).as_bytes(), from)
        .unwrap();
    wait(withdraw, false);
    assert_eq!(unsafe { group.release.unwrap()(context, withdraw) }, 0);
    assert_ne!(observe(), (0, 2, 7));
    server.set_nonblocking(true).unwrap();
    for _ in 0..16 {
        match server.recv_from(&mut buf) {
            Ok((count, owner)) => {
                assert_eq!(owner, from);
                let request = std::str::from_utf8(&buf[..count]).unwrap();
                if request.starts_with("REGISTER ") {
                    assert_eq!(request, last, "new registration after confirmed withdrawal");
                } else {
                    assert!(request.starts_with("OPTIONS "));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
            Err(error) => panic!("could not check drained registrar: {error}"),
        }
    }
    panic!("too many packets after confirmed withdrawal");
}

/// Cancel an outbound SIP dialog after the provider reports real remote ringing.
unsafe fn cancel_ringing(
    context: *mut c_void,
    provider: &abi::rptadv_phone_provider_v2,
    server: &UdpSocket,
    registered: SocketAddr,
) -> String {
    use registrar::{header, receive_register, response};

    let dial = abi::rptadv_peer_bytes_v1 {
        data: b"741".as_ptr(),
        length: 3,
    };
    let mut pending = ptr::null_mut();
    let mut peer = ptr::null_mut();
    let mut progress = abi::rptadv_phone_progress_v1 {
        struct_size: size_of::<abi::rptadv_phone_progress_v1>() as u32,
        abi_version: 1,
        ringing: 0,
        final_status: 0,
        pcm: ptr::null_mut(),
        capacity: 0,
        frames: 0,
        sample_rate: 0,
        reserved: 0,
    };
    let begin = provider.begin.unwrap();
    let poll = provider.poll.unwrap();
    let cancel = provider.cancel.unwrap();
    let port = [1u8; 16];
    let account = [2u8; 16];
    for (generation, capacity) in [(0, 160), (7, 0)] {
        assert_eq!(
            unsafe {
                begin(
                    context,
                    port.as_ptr(),
                    account.as_ptr(),
                    generation,
                    dial,
                    capacity,
                    &mut pending,
                )
            },
            -1
        );
        assert!(pending.is_null());
    }
    for (port, account, generation, destination) in [
        (ptr::null(), account.as_ptr(), 7, b"741".as_slice()),
        (port.as_ptr(), ptr::null(), 7, b"741".as_slice()),
        (port.as_ptr(), account.as_ptr(), 6, b"741".as_slice()),
        (port.as_ptr(), account.as_ptr(), 7, b"\xff".as_slice()),
    ] {
        let invalid = abi::rptadv_peer_bytes_v1 {
            data: destination.as_ptr(),
            length: destination.len(),
        };
        let mut rejected = context;
        assert_eq!(
            unsafe {
                begin(
                    context,
                    port,
                    account,
                    generation,
                    invalid,
                    160,
                    &mut rejected,
                )
            },
            -1
        );
        assert!(rejected.is_null());
    }
    assert_eq!(
        unsafe { poll(context, ptr::null_mut(), &mut progress, &mut peer) },
        -1
    );
    assert!(peer.is_null());
    assert_eq!(
        unsafe {
            begin(
                context,
                [1u8; 16].as_ptr(),
                [2u8; 16].as_ptr(),
                7,
                dial,
                160,
                &mut pending,
            )
        },
        0
    );
    assert!(!pending.is_null());

    // Validate only the input header before any native INVITE starts. After a
    // rejected buffer the same valid pending call must still work.
    let size = progress.struct_size;
    for (size, version, reserved, capacity) in [
        (size - 1, 1, 0, 0),
        (size, 0, 0, 0),
        (size, 1, 1, 0),
        (size, 1, 0, 160),
    ] {
        progress.struct_size = size;
        progress.abi_version = version;
        progress.reserved = reserved;
        progress.capacity = capacity;
        assert_eq!(
            unsafe { poll(context, pending, &mut progress, &mut peer) },
            -1
        );
        assert!(peer.is_null());
    }
    progress.struct_size = size;
    progress.abi_version = 1;
    progress.reserved = 0;
    progress.capacity = 0;
    assert_eq!(
        unsafe { poll(context, pending, &mut progress, &mut peer) },
        1
    );

    let mut wire = [0; 8192];
    let (invite, source) = receive_register(server, &mut wire).unwrap();
    assert_eq!(source, registered);
    assert!(invite.starts_with("INVITE sip:741@"));
    let dialog = header(&invite, "Call-ID").to_owned();
    server
        .send_to(response(&invite, 180, false).as_bytes(), registered)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        assert_eq!(
            unsafe { poll(context, pending, &mut progress, &mut peer) },
            1
        );
        assert!(peer.is_null());
        assert_eq!(
            (progress.final_status, progress.frames, progress.sample_rate),
            (0, 0, 0)
        );
        if progress.ringing == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pending call did not report ringing"
        );
        thread::sleep(Duration::from_millis(5));
    }
    unsafe { cancel(context, pending) };

    let deadline = Instant::now() + Duration::from_secs(4);
    let cancelled = loop {
        let (request, source) = receive_register(server, &mut wire).unwrap();
        assert_eq!(source, registered);
        assert_eq!(header(&request, "Call-ID"), dialog);
        if request.starts_with("CANCEL ") {
            break request;
        }
        // An in-flight retransmission can precede CANCEL on a slow runner.
        assert!(request.starts_with("INVITE sip:741@"));
        assert!(Instant::now() < deadline, "the ringing call did not cancel");
    };
    for (request, status) in [(&cancelled, 200), (&invite, 487)] {
        server
            .send_to(response(request, status, false).as_bytes(), registered)
            .unwrap();
    }
    let (ack, source) = receive_register(server, &mut wire).unwrap();
    assert_eq!(source, registered);
    assert!(ack.starts_with("ACK "));
    assert_eq!(header(&ack, "Call-ID"), dialog);
    dialog
}

/// Originate and retire the same real loopback SIP dialog through either frontend.
///
/// `context` and the provider and peer callbacks must belong to the same live host.
pub(crate) unsafe fn originate_and_release(
    context: *mut c_void,
    raw: *const abi::rptadv_phone_provider_v2,
    peer_info: impl FnOnce(*mut c_void, *mut abi::rptadv_peer_info_v1) -> i32,
    peer_destroy: unsafe extern "C" fn(*mut c_void, *mut c_void),
    mut stopped: impl FnMut() -> bool,
) {
    use registrar::{header, receive_register, response};
    use std::io::ErrorKind;

    let provider = unsafe { raw.as_ref() }.unwrap();
    let begin = provider.begin.unwrap();
    let poll = provider.poll.unwrap();
    let cancel = provider.cancel.unwrap();
    let mut outcome = None;
    unsafe {
        while_registered(context, raw, |server, registered| {
            let cancelled_dialog = cancel_ringing(context, provider, server, registered);
            let authority = server.local_addr().unwrap();
            let media = UdpSocket::bind("127.0.0.1:0").unwrap();
            outcome = Some(std::thread::scope(|scope| {
                let peer = scope.spawn(|| {
                        let mut wire = [0; 8192];
                        let (invite, source) = match receive_register(server, &mut wire) {
                            Ok(received) => received,
                            Err(error) if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => return None,
                            Err(error) => panic!("registrar did not receive a valid INVITE: {error}"),
                        };
                        assert!(invite.starts_with("INVITE "));
                        assert_eq!(source, registered);
                        let uri = invite.split_whitespace().nth(1).unwrap();
                        let (scheme, address) = uri.split_once(':').unwrap();
                        assert!(scheme.eq_ignore_ascii_case("sip"));
                        let (user, host) = address.split_once('@').unwrap();
                        assert_eq!(host.parse::<std::net::SocketAddr>().unwrap(), authority);
                        // Decode the user exactly once. A literal pound is invalid on the wire.
                        let mut decoded = Vec::new();
                        let mut wire_user = user.bytes();
                        while let Some(byte) = wire_user.next() {
                            if byte == b'%' {
                                let mut hex = || char::from(wire_user.next().unwrap()).to_digit(16).unwrap() as u8;
                                decoded.push((hex() << 4) | hex());
                            } else {
                                assert!(byte.is_ascii_digit() || byte == b'*');
                                decoded.push(byte);
                            }
                        }
                        assert_eq!(decoded, b"18*52#");
                        let dialog = header(&invite, "Call-ID").to_owned();
                        assert_ne!(dialog, cancelled_dialog);
                        let answer = format!("v=0\r\no=test 1 1 IN IP4 127.0.0.1\r\ns=private\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=ptime:20\r\na=sendrecv\r\n", media.local_addr().unwrap().port());
                        let reply = response(&invite, 200, false).replace("Content-Length: 0\r\n\r\n",
                            &format!("Contact: <sip:recipient@{authority}>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{answer}", answer.len()));
                        server.send_to(reply.as_bytes(), source).unwrap();
                        let (ack, from) = receive_register(server, &mut wire).unwrap();
                        assert!(ack.starts_with("ACK "));
                        assert_eq!(header(&ack, "Call-ID"), dialog);
                        assert_eq!(from, registered);
                        let (bye, from) = receive_register(server, &mut wire).unwrap();
                        assert!(bye.starts_with("BYE "));
                        assert_eq!(header(&bye, "Call-ID"), dialog);
                        assert_eq!(from, registered);
                        server.send_to(response(&bye, 200, false).as_bytes(), from).unwrap();
                        Some(())
                    });
                let mut call = std::ptr::null_mut();
                let target = b"18*52#";
                let dial = abi::rptadv_peer_bytes_v1 {
                    data: target.as_ptr(),
                    length: target.len(),
                };
                let mut pending = std::ptr::null_mut();
                let mut status = begin(
                    context,
                    [1u8; 16].as_ptr(),
                    [2u8; 16].as_ptr(),
                    7,
                    dial,
                    160,
                    &mut pending,
                );
                if status == 0 {
                    assert!(!pending.is_null());
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(35);
                    loop {
                        status = poll(context, pending, std::ptr::null_mut(), &mut call);
                        if status != 1 || std::time::Instant::now() >= deadline {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    cancel(context, pending);
                }
                let metadata = (!call.is_null()).then(|| {
                    let send = provider.send_prepared_timed.unwrap();
                    let oversized = vec![0u8; 65_528];
                    let byte = [0u8];
                    for (data, bytes, frames) in [
                        (byte.as_ptr(), 0, 160),
                        (oversized.as_ptr(), oversized.len(), 160),
                        (std::ptr::null(), 1, 160),
                        (byte.as_ptr(), 1, 0),
                    ] {
                        assert_eq!(send(context, call, data, bytes, frames, 0, 200), -1);
                    }
                    let mut info: abi::rptadv_peer_info_v1 = std::mem::zeroed();
                    info.struct_size = size_of::<abi::rptadv_peer_info_v1>() as u32;
                    info.abi_version = 1;
                    let result = peer_info(call, &mut info);
                    peer_destroy(context, call);
                    (result, info.account_generation, info.qso_generation)
                });
                (status, metadata, peer.join())
            }));
        });
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while !stopped() {
        assert!(
            std::time::Instant::now() < deadline,
            "phone owner did not join"
        );
        std::thread::yield_now();
    }
    eprintln!("SIP account withdrawn and frontend joined");
    let (status, metadata, dialog) = outcome.unwrap();
    let dialog = dialog.unwrap();
    assert_eq!(
        status,
        0,
        "registered SIP originate returned {status}; wire dialog {}",
        dialog.is_some()
    );
    assert!(
        dialog.is_some(),
        "registrar did not settle the same SIP dialog"
    );
    assert!(
        metadata.is_some_and(|(result, account, qso)| result == 0 && account == 7 && qso != 0),
        "SIP call did not expose the expected ABI1 metadata"
    );
}

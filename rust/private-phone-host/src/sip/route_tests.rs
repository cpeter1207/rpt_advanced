//! Drive Sofia's actual registrar and pending call queue from two distinct UDP sources.
use super::registration::{Error, Worker, calls::Dial};
use crate::accounts::Route;
use crate::test_sip_registrar as registrar;
use crate::{
    phone::{AccountRow, PreparedAccount, Protocol},
    sip_provider::{Provider, Status},
};
use std::{
    net::{SocketAddr, UdpSocket},
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};

pub(super) fn invite(socket: &UdpSocket, target: SocketAddr, id: &str) {
    let port = socket.local_addr().unwrap().port();
    let body = "v=0\r\no=remote 1 1 IN IP4 127.0.0.1\r\ns=test\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio 9000 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\n";
    let packet = format!(
        "INVITE sip:desk@{target} SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:{port};branch=z9hG4bK-{id};rport\r\nMax-Forwards: 70\r\nFrom: <sip:caller@fixture.invalid>;tag=caller-{id}\r\nTo: <sip:desk@{target}>\r\nCall-ID: phone-{id}@fixture.invalid\r\nCSeq: 1 INVITE\r\nContact: <sip:caller@127.0.0.1:{port}>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",
        body.len(),
    );
    socket.send_to(packet.as_bytes(), target).unwrap();
}

pub(super) fn provider() -> Arc<Provider> {
    let provider_path = std::env::var_os("RPTADV_SIP_TEST_PROVIDER")
        .map(PathBuf::from)
        .unwrap_or_else(|| "librptadv_sip_adapter.so.2".into());
    unsafe { Provider::load(&provider_path) }.unwrap()
}

fn worker() -> Worker {
    Worker::from_provider(provider()).unwrap()
}

pub(super) fn socket() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    socket
}

pub(super) fn route(server: &UdpSocket, account_id: u8, generation: u64) -> Arc<Route> {
    route_for(server, account_id, generation, Protocol::Sip)
}

fn route_for(
    server: &UdpSocket,
    account_id: u8,
    generation: u64,
    protocol: Protocol,
) -> Arc<Route> {
    let peer = server.local_addr().unwrap();
    let account = Arc::new(
        PreparedAccount::copy(AccountRow {
            port_id: [2; 16],
            account_id: [account_id; 16],
            generation,
            protocol,
            server: "127.0.0.1",
            port: peer.port(),
            username: "desk",
            credential: b"fixture",
            jitter_ms: [20, 60, 120],
        })
        .unwrap(),
    );
    Arc::new(Route::new(account, peer).unwrap())
}

fn accept_registration(upstream: &UdpSocket) -> SocketAddr {
    accept_registration_with_expiry(upstream, None).0
}

fn accept_registration_with_expiry(
    upstream: &UdpSocket,
    expires: Option<u16>,
) -> (SocketAddr, String) {
    let mut bytes = [0; 8192];
    let (initial, target) = registrar::receive_register(upstream, &mut bytes).unwrap();
    assert!(initial.starts_with("REGISTER "));
    upstream
        .send_to(registrar::response(&initial, 401, true).as_bytes(), target)
        .unwrap();
    let (authenticated, source) = registrar::receive_register(upstream, &mut bytes).unwrap();
    assert_eq!(source, target);
    assert!(registrar::header(&authenticated, "Authorization").contains("username=\"desk\""));
    upstream
        .send_to(
            registrar::response_with_expiry(&authenticated, 200, false, expires).as_bytes(),
            target,
        )
        .unwrap();
    (target, authenticated)
}

pub(super) fn wait_for<T>(label: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if let Some(result) = check() {
            return result;
        }
        assert!(Instant::now() < deadline, "{label}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_state(worker: &Worker, route: &Route, state: u32) -> Status {
    let account = route.account.account_id().to_string();
    wait_for(
        "registration did not reach the expected generation and state",
        || {
            let (quiescent, rows) = worker.observe().unwrap();
            quiescent.then_some(())?;
            rows.into_iter().find_map(|(id, status)| {
                (id == account && status.generation == route.generation() && status.state == state)
                    .then_some(status)
            })
        },
    )
}

fn accept_invite(
    worker: &Worker,
    upstream: &UdpSocket,
    target: SocketAddr,
    route: &Arc<Route>,
    id: &str,
) {
    invite(upstream, target, id);
    let receipt = wait_for("registered transport was refused", || worker.incoming());
    assert!(Arc::ptr_eq(route, &receipt.account));
}

fn jitter_provider() -> Arc<crate::JitterProvider> {
    let jitter = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
        .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
    // SAFETY: The fixture provisions the pinned jitter provider shared library.
    unsafe { crate::JitterProvider::load(std::path::Path::new(&jitter)) }.unwrap()
}

fn dial(worker: &Worker, route: &Route) -> Dial {
    worker
        .client()
        .originate(
            route,
            "fixture-radio",
            format!("sip:742@{}", route.remote()),
            jitter_provider(),
            Arc::default(),
        )
        .unwrap()
}

fn expect_dial_refusal(mut dial: Dial) {
    wait_for("SIP dial refusal never reached the caller", || {
        match dial.try_complete() {
            Err(error @ Error::Call) => {
                assert_eq!(error.to_string(), "SIP call is unavailable");
                Some(())
            }
            Ok(None) => None,
            _ => panic!("an unavailable SIP route acquired a dial owner"),
        }
    });
    assert!(matches!(dial.try_complete(), Err(Error::Call)));
}

fn stop_registered(worker: &mut Worker, registrars: &[(&UdpSocket, SocketAddr)]) {
    thread::scope(|scope| {
        let retirer = scope.spawn(|| {
            for &(upstream, contact) in registrars {
                let mut bytes = [0; 8192];
                let deadline = Instant::now() + Duration::from_secs(4);
                let (withdrawal, target) = loop {
                    let (packet, target) =
                        registrar::receive_register(upstream, &mut bytes).unwrap();
                    if packet.starts_with("REGISTER ") {
                        break (packet, target);
                    }
                    assert!(Instant::now() < deadline);
                };
                assert_eq!(target, contact);
                assert_eq!(registrar::header(&withdrawal, "Expires"), "0");
                upstream
                    .send_to(
                        registrar::response(&withdrawal, 200, false).as_bytes(),
                        target,
                    )
                    .unwrap();
            }
        });
        worker.stop().unwrap();
        retirer.join().unwrap();
    });
}

#[test]
fn only_registered_transport_source_can_present_a_private_invite() {
    let upstream = socket();
    let foreign = socket();
    let route = route(&upstream, 3, 7);
    let mut worker = worker();
    worker.apply(vec![Arc::clone(&route)]).unwrap();
    let target = accept_registration(&upstream);
    wait_for_state(&worker, &route, 2);

    invite(&foreign, target, "foreign");
    let mut bytes = [0; 8192];
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        assert!(
            worker.incoming().is_none(),
            "foreign transport obtained a receipt"
        );
        let (count, source) = foreign.recv_from(&mut bytes).unwrap();
        assert_eq!(source, target);
        if bytes[..count].starts_with(b"SIP/2.0 403 ") {
            break;
        }
        assert!(Instant::now() < deadline);
    }
    accept_invite(&worker, &upstream, target, &route, "valid");
    stop_registered(&mut worker, &[(&upstream, target)]);
}

#[test]
fn denied_registration_only_retires_its_own_generation() {
    let healthy = socket();
    let rejecting = socket();
    let retained = route(&healthy, 3, 7);
    let rejected = route(&rejecting, 4, 7);
    let mut worker = worker();
    worker
        .apply(vec![Arc::clone(&retained), Arc::clone(&rejected)])
        .unwrap();
    let healthy_contact = accept_registration(&healthy);
    let (initial, rejected_contact) =
        registrar::receive_register(&rejecting, &mut [0; 8192]).unwrap();
    assert!(initial.starts_with("REGISTER "));
    rejecting
        .send_to(
            registrar::response(&initial, 403, false).as_bytes(),
            rejected_contact,
        )
        .unwrap();
    let terminal = wait_for_state(&worker, &rejected, 7);
    assert_eq!((terminal.registrations, terminal.accepted_expires), (0, 0));
    expect_dial_refusal(dial(&worker, &rejected));
    wait_for_state(&worker, &retained, 2);
    accept_invite(&worker, &healthy, healthy_contact, &retained, "retained");

    let replacement = route(&rejecting, 4, 8);
    worker
        .apply(vec![Arc::clone(&retained), Arc::clone(&replacement)])
        .unwrap();
    let replacement_contact = accept_registration(&rejecting);
    assert_eq!(wait_for_state(&worker, &replacement, 2).registrations, 1);
    assert_eq!(wait_for_state(&worker, &retained, 2).registrations, 1);
    accept_invite(
        &worker,
        &rejecting,
        replacement_contact,
        &replacement,
        "replacement",
    );
    stop_registered(
        &mut worker,
        &[
            (&healthy, healthy_contact),
            (&rejecting, replacement_contact),
        ],
    );
}

#[test]
fn unsuitable_account_leaves_a_prepared_sip_selection_unpublished() {
    let healthy = socket();
    let queued = socket();
    let other_transport = socket();
    let retained = route(&healthy, 3, 7);
    let added = route(&queued, 4, 1);
    let iax = route_for(&other_transport, 5, 1, Protocol::Iax2);
    let mut worker = worker();
    worker.apply(vec![Arc::clone(&retained)]).unwrap();
    let healthy_contact = accept_registration(&healthy);
    wait_for_state(&worker, &retained, 2);

    let error = worker
        .apply(vec![Arc::clone(&retained), Arc::clone(&added), iax])
        .unwrap_err();
    assert_eq!(error, Error::Provider(crate::sip_provider::Error::Contract));
    assert_eq!(
        error.to_string(),
        "invalid SIP registration provider contract"
    );
    assert_eq!(wait_for_state(&worker, &retained, 2).registrations, 1);
    assert_eq!(worker.observe().unwrap().1.len(), 1);

    queued
        .set_read_timeout(Some(Duration::from_millis(25)))
        .unwrap();
    assert!(matches!(
        queued.recv_from(&mut [0; 2048]).unwrap_err().kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ));
    queued
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();

    worker
        .apply(vec![Arc::clone(&retained), Arc::clone(&added)])
        .unwrap();
    let added_contact = accept_registration(&queued);
    assert_eq!(wait_for_state(&worker, &retained, 2).registrations, 1);
    assert_eq!(wait_for_state(&worker, &added, 2).registrations, 1);
    stop_registered(
        &mut worker,
        &[(&healthy, healthy_contact), (&queued, added_contact)],
    );
}

#[test]
fn pending_dial_retires_during_registrar_reauthentication() {
    let upstream = socket();
    let account = route(&upstream, 3, 7);
    let mut worker = worker();
    worker.apply(vec![Arc::clone(&account)]).unwrap();
    let (contact, registered) = accept_registration_with_expiry(&upstream, Some(8));
    let first = wait_for_state(&worker, &account, 2);
    let registration_id = registrar::header(&registered, "Call-ID");

    let send = |message: String| upstream.send_to(message.as_bytes(), contact).unwrap();
    let receive = |deadline: Instant, wire: &mut [u8]| {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("SIP refresh or dial did not progress");
        upstream.set_read_timeout(Some(remaining)).unwrap();
        let (packet, source) = registrar::receive_register(&upstream, wire).unwrap();
        assert_eq!(source, contact);
        packet
    };
    let mut wire = [0; 8192];
    let mut pending = dial(&worker, &account);
    let invite = receive(Instant::now() + Duration::from_secs(4), &mut wire);
    assert!(invite.starts_with(&format!("INVITE sip:742@{} ", account.remote())));
    let call_id = registrar::header(&invite, "Call-ID");
    let cseq = registrar::header(&invite, "CSeq")
        .strip_suffix(" INVITE")
        .unwrap();
    send(registrar::response(&invite, 100, false));

    let deadline = Instant::now() + Duration::from_secs(12);
    let refresh = loop {
        let packet = receive(deadline, &mut wire);
        if packet.starts_with("REGISTER ") {
            assert_eq!(registrar::header(&packet, "Call-ID"), registration_id);
            assert_ne!(registrar::header(&packet, "Expires"), "0");
            break packet;
        }
        assert!(packet.starts_with("INVITE "));
        assert_eq!(registrar::header(&packet, "Call-ID"), call_id);
        send(registrar::response(&packet, 100, false));
    };
    assert!(matches!(pending.try_complete(), Ok(None)));
    let challenge = registrar::response(&refresh, 401, true)
        .replace("realm=\"fixture\"", "realm=\"fixture-refresh\"");
    send(challenge.clone());

    // Keep the refresh unresolved until the exact old dialog has drained.
    let mut authenticated = None;
    let mut cancelled = false;
    let mut acknowledged = false;
    let deadline = Instant::now() + Duration::from_secs(4);
    while authenticated.is_none() || !acknowledged {
        let packet = receive(deadline, &mut wire);
        let method = packet.split_ascii_whitespace().next().unwrap();
        if method == "REGISTER" {
            assert_eq!(registrar::header(&packet, "Call-ID"), registration_id);
            if registrar::header(&packet, "CSeq") == registrar::header(&refresh, "CSeq") {
                send(challenge.clone());
            } else {
                assert!(packet.lines().filter_map(|line| line.split_once(':')).any(
                    |(name, value)| {
                        name.eq_ignore_ascii_case("Authorization")
                            && value.contains("realm=\"fixture-refresh\"")
                    }
                ));
                authenticated = Some(packet);
            }
            continue;
        }
        assert_eq!(registrar::header(&packet, "Call-ID"), call_id);
        assert_eq!(
            registrar::header(&packet, "From"),
            registrar::header(&invite, "From")
        );
        assert_eq!(
            registrar::header(&packet, "CSeq"),
            format!("{cseq} {method}")
        );
        match method {
            "CANCEL" => {
                send(registrar::response(&packet, 200, false));
                send(registrar::response(&invite, 487, false));
                cancelled = true;
            }
            "ACK" => {
                assert!(cancelled);
                acknowledged = true;
            }
            "INVITE" => {
                send(registrar::response(&packet, 100, false));
            }
            _ => panic!("unexpected SIP method while retiring the old dial: {method}"),
        }
    }
    expect_dial_refusal(pending);
    assert_eq!(
        wait_for_state(&worker, &account, 1).registrations,
        first.registrations
    );
    send(registrar::response_with_expiry(
        &authenticated.unwrap(),
        200,
        false,
        Some(60),
    ));
    assert_eq!(
        wait_for_state(&worker, &account, 2).registrations,
        first.registrations + 1
    );

    let retried = dial(&worker, &account);
    let deadline = Instant::now() + Duration::from_secs(4);
    let next = receive(deadline, &mut wire);
    assert!(next.starts_with(&format!("INVITE sip:742@{} ", account.remote())));
    assert_ne!(registrar::header(&next, "Call-ID"), call_id);
    send(registrar::response(&next, 486, false));
    let ack = receive(deadline, &mut wire);
    assert!(ack.starts_with("ACK "));
    assert_eq!(
        registrar::header(&ack, "Call-ID"),
        registrar::header(&next, "Call-ID")
    );
    expect_dial_refusal(retried);
    stop_registered(&mut worker, &[(&upstream, contact)]);
}

#[test]
fn incoming_receipt_is_rechecked_during_registrar_reauthentication() {
    let upstream = socket();
    let account = route(&upstream, 3, 7);
    let mut worker = worker();
    let jitter = jitter_provider();
    worker.apply(vec![Arc::clone(&account)]).unwrap();
    let (contact, registered) = accept_registration_with_expiry(&upstream, Some(8));
    let first = wait_for_state(&worker, &account, 2);

    // Hold the same foreground handoff that the frontend normally prepares on its next turn.
    invite(&upstream, contact, "already-offered");
    let held = wait_for("first inbound offer was not handed off", || {
        worker.incoming()
    });
    assert!(Arc::ptr_eq(&account, &held.account));

    let deferred = Arc::clone(&worker.client().handoff_deferred);
    let mut backlogged_replies = [None; 10];
    for index in 0..backlogged_replies.len() {
        invite(&upstream, contact, &format!("backlog-{index}"));
    }
    wait_for(
        "incoming receipt queue did not defer the remaining offers",
        || deferred.load(Ordering::Acquire).then_some(()),
    );

    let receive = |deadline: Instant| {
        upstream
            .set_read_timeout(Some(
                deadline.checked_duration_since(Instant::now()).unwrap(),
            ))
            .unwrap();
        let (packet, source) = registrar::receive_register(&upstream, &mut [0; 8192]).unwrap();
        assert_eq!(source, contact);
        packet
    };
    let deadline = Instant::now() + Duration::from_secs(12);
    let refresh = loop {
        let packet = receive(deadline);
        if packet.starts_with("REGISTER ") {
            assert_eq!(
                registrar::header(&packet, "Call-ID"),
                registrar::header(&registered, "Call-ID")
            );
            assert_ne!(registrar::header(&packet, "Expires"), "0");
            break packet;
        }
    };
    let challenge = registrar::response(&refresh, 401, true)
        .replace("realm=\"fixture\"", "realm=\"fixture-refresh\"");
    upstream.send_to(challenge.as_bytes(), contact).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    let authenticated = loop {
        let packet = receive(deadline);
        if packet.starts_with("REGISTER ") {
            assert_eq!(
                registrar::header(&packet, "Call-ID"),
                registrar::header(&registered, "Call-ID")
            );
            if registrar::header(&packet, "CSeq") != registrar::header(&refresh, "CSeq") {
                assert!(packet.lines().filter_map(|line| line.split_once(':')).any(
                    |(name, value)| {
                        name.eq_ignore_ascii_case("Authorization")
                            && value.contains("realm=\"fixture-refresh\"")
                    }
                ));
                break packet;
            }
            upstream.send_to(challenge.as_bytes(), contact).unwrap();
        }
    };
    assert_eq!(
        wait_for_state(&worker, &account, 1).registrations,
        first.registrations
    );
    assert!(matches!(
        held.prepare(Arc::clone(&jitter)),
        Err(Error::Call)
    ));

    // The foreground abandons the queued receipts without answering any call.
    for _ in 0..8 {
        let receipt = worker.incoming().expect("queued receipt was lost");
        assert!(Arc::ptr_eq(&account, &receipt.account));
        drop(receipt);
    }
    assert!(worker.incoming().is_none());
    let deadline = Instant::now() + Duration::from_secs(4);
    while backlogged_replies.iter().any(Option::is_none) {
        let packet = receive(deadline);
        if !packet.starts_with("SIP/2.0 ") || packet.starts_with("SIP/2.0 1") {
            continue;
        }
        let call_id = registrar::header(&packet, "Call-ID");
        let Some(index) = call_id
            .strip_prefix("phone-backlog-")
            .and_then(|id| id.strip_suffix("@fixture.invalid"))
            .and_then(|id| id.parse::<usize>().ok())
        else {
            continue;
        };
        assert_eq!(registrar::header(&packet, "CSeq"), "1 INVITE");
        let status = if packet.starts_with("SIP/2.0 403 ") {
            403
        } else {
            assert!(packet.starts_with("SIP/2.0 480 "));
            480
        };
        let prior = backlogged_replies[index].replace(status);
        assert!(prior.is_none_or(|prior| prior == status));
        let port = account.remote().port();
        let to = registrar::header(&packet, "To");
        let ack = format!(
            "ACK sip:desk@{contact} SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:{port};branch=z9hG4bK-backlog-{index};rport\r\nMax-Forwards: 70\r\nFrom: <sip:caller@fixture.invalid>;tag=caller-backlog-{index}\r\nTo: {to}\r\nCall-ID: {call_id}\r\nCSeq: 1 ACK\r\nContent-Length: 0\r\n\r\n"
        );
        upstream.send_to(ack.as_bytes(), contact).unwrap();
    }
    // The two undispatched offers were denied during reauthentication.
    assert_eq!(
        backlogged_replies
            .iter()
            .filter(|reply| **reply == Some(403))
            .count(),
        2
    );

    invite(&upstream, contact, "during-refresh");
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let packet = receive(deadline);
        if packet.starts_with("SIP/2.0 ")
            && !packet.starts_with("SIP/2.0 1")
            && registrar::header(&packet, "Call-ID") == "phone-during-refresh@fixture.invalid"
        {
            assert!(
                packet.starts_with("SIP/2.0 480 "),
                "expected temporarily unavailable: {}",
                packet.lines().next().unwrap()
            );
            break;
        }
    }
    assert!(worker.incoming().is_none());
    upstream
        .send_to(
            registrar::response_with_expiry(&authenticated, 200, false, Some(60)).as_bytes(),
            contact,
        )
        .unwrap();
    assert_eq!(
        wait_for_state(&worker, &account, 2).registrations,
        first.registrations + 1
    );
    invite(&upstream, contact, "renewed");
    let fresh = wait_for("renewed registration did not deliver an offer", || {
        worker.incoming()
    });
    assert!(Arc::ptr_eq(&account, &fresh.account));
    let call = fresh
        .prepare(jitter)
        .expect("renewed inbound offer must prepare media");
    assert_eq!(call.shared.generations().0, account.generation());
    assert_eq!(call.shared.source, upstream.local_addr().unwrap());
    drop(call);
    upstream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    stop_registered(&mut worker, &[(&upstream, contact)]);
}

#[test]
fn removing_a_pending_registration_fences_its_late_success() {
    let healthy = socket();
    let awaiting = socket();
    let retained = route(&healthy, 3, 7);
    let removed = route(&awaiting, 4, 7);
    let mut worker = worker();
    worker
        .apply(vec![Arc::clone(&retained), Arc::clone(&removed)])
        .unwrap();
    let healthy_contact = accept_registration(&healthy);
    let mut wire = [0; 8192];
    let (initial, pending_contact) = registrar::receive_register(&awaiting, &mut wire).unwrap();
    assert!(initial.starts_with("REGISTER "));
    assert_eq!(wait_for_state(&worker, &removed, 1).registrations, 0);
    wait_for_state(&worker, &retained, 2);

    worker.apply(vec![Arc::clone(&retained)]).unwrap();
    awaiting
        .send_to(
            registrar::response(&initial, 200, false).as_bytes(),
            pending_contact,
        )
        .unwrap();
    awaiting
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    wait_for("pending registration did not retire after removal", || {
        let (quiescent, rows) = worker.observe().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, retained.account.account_id().to_string());
        assert_eq!((rows[0].1.state, rows[0].1.registrations), (2, 1));
        if quiescent {
            return Some(());
        }
        // If Sofia withdraws a late native binding during shutdown, acknowledge it.
        match registrar::receive_register(&awaiting, &mut wire) {
            Ok((packet, source)) => {
                assert!(packet.starts_with("REGISTER "));
                assert_eq!(source, pending_contact);
                assert_eq!(
                    registrar::header(&packet, "Call-ID"),
                    registrar::header(&initial, "Call-ID")
                );
                awaiting
                    .send_to(registrar::response(&packet, 200, false).as_bytes(), source)
                    .unwrap();
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => panic!("registrar while retiring pending account: {error}"),
        }
        None
    });
    invite(&awaiting, pending_contact, "retired");
    accept_invite(
        &worker,
        &healthy,
        healthy_contact,
        &retained,
        "still-registered",
    );
    assert!(worker.incoming().is_none());
    stop_registered(&mut worker, &[(&healthy, healthy_contact)]);
}

#[test]
fn a_new_selection_retains_registration_waiting_for_old_withdrawal() {
    let retiring = socket();
    let replacement = socket();
    let added = socket();
    let original = route(&retiring, 5, 1);
    let pending = route(&replacement, 5, 2);
    let new = route(&added, 6, 1);
    let mut worker = worker();
    worker.apply(vec![Arc::clone(&original)]).unwrap();
    let old_contact = accept_registration(&retiring);
    wait_for_state(&worker, &original, 2);

    worker.apply(vec![Arc::clone(&pending)]).unwrap();
    let mut wire = [0; 8192];
    let (withdrawal, source) = registrar::receive_register(&retiring, &mut wire).unwrap();
    assert_eq!(source, old_contact);
    assert_eq!(registrar::header(&withdrawal, "Expires"), "0");

    // The replacement is still dormant while the old registrar owns its binding.
    worker
        .apply(vec![Arc::clone(&pending), Arc::clone(&new)])
        .unwrap();
    let (quiescent, rows) = worker.observe().unwrap();
    assert!(!quiescent);
    assert!(rows.iter().all(|(_, status)| status.registrations == 0));
    expect_dial_refusal(dial(&worker, &original));
    expect_dial_refusal(dial(&worker, &pending));

    retiring
        .send_to(
            registrar::response(&withdrawal, 200, false).as_bytes(),
            source,
        )
        .unwrap();
    let replacement_contact = accept_registration(&replacement);
    let added_contact = accept_registration(&added);
    assert_eq!(wait_for_state(&worker, &pending, 2).registrations, 1);
    assert_eq!(wait_for_state(&worker, &new, 2).registrations, 1);

    invite(&added, added_contact, "second-current-account");
    let receipt = wait_for(
        "the second current account did not deliver its offer",
        || worker.incoming(),
    );
    assert!(Arc::ptr_eq(&receipt.account, &new));
    let call = receipt.prepare(jitter_provider()).unwrap();
    assert_eq!(call.shared.generations().0, new.generation());
    assert_eq!(call.shared.source, added.local_addr().unwrap());
    drop(call);

    stop_registered(
        &mut worker,
        &[(&replacement, replacement_contact), (&added, added_contact)],
    );
}

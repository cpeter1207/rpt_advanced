//! Actual shared host client, native Sofia account and an independent UDP registrar.
#[path = "support/sip_registrar.rs"]
mod registrar;

use rptadv_private_phone_host::sip_provider::{Provider, Settings};
use std::{
    net::UdpSocket,
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

#[test]
fn private_sip_account_registers_on_activation_and_retires_on_its_owner() {
    let path = std::env::var_os("RPTADV_SIP_TEST_PROVIDER")
        .map(PathBuf::from)
        .unwrap_or_else(|| "librptadv_sip_adapter.so.2".into());
    // SAFETY: the deployment/staged SDK selects this native provider.
    let provider = unsafe { Provider::load(&path) }.expect("load the real native SIP provider");
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let address = socket.local_addr().unwrap().to_string();
    let retained = Arc::clone(&provider);
    let registrar = thread::spawn(move || {
        let mut bytes = [0; 8192];
        let (initial, address) = registrar::receive_register(&socket, &mut bytes).unwrap();
        assert!(initial.starts_with("REGISTER "));
        socket
            .send_to(registrar::response(&initial, 401, true).as_bytes(), address)
            .unwrap();
        let (authenticated, peer) = registrar::receive_register(&socket, &mut bytes).unwrap();
        assert_eq!(peer, address);
        assert!(
            registrar::header(&authenticated, "Authorization").contains("username=\"synthetic\"")
        );
        let accepted_at = Instant::now();
        socket
            .send_to(
                registrar::response(&authenticated, 200, false).as_bytes(),
                peer,
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(24);
        let mut packets = 0;
        let mut first = None;
        let mut periodic_gap = None;
        let (withdrawal, source) = loop {
            socket
                .set_read_timeout(Some(
                    deadline
                        .checked_duration_since(Instant::now())
                        .expect("fixture withdrawal deadline"),
                ))
                .unwrap();
            let (register, source) =
                registrar::receive_with_keepalives(&socket, &mut bytes, |request, source| {
                    assert_eq!(source, peer);
                    packets += 1;
                    // Sofia reuses the template's Call-ID and CSeq. Require a
                    // new transaction near the scheduled interval, even if the
                    // UDP socket sees extra sends or retries before withdrawal.
                    let branch = registrar::header(request, "Via")
                        .split(';')
                        .find_map(|part| part.trim().strip_prefix("branch="))
                        .expect("fixture OPTIONS Via must have a branch");
                    let elapsed = accepted_at.elapsed();
                    let (immediate, initial_branch) =
                        first.get_or_insert_with(|| (elapsed, branch.to_owned()));
                    let gap = elapsed - *immediate;
                    if branch != initial_branch.as_str() && gap >= Duration::from_secs(4) {
                        periodic_gap.get_or_insert(gap);
                    }
                })
                .unwrap();
            assert_eq!(source, peer);
            assert!(register.starts_with("REGISTER "));
            assert_eq!(
                registrar::header(&register, "Call-ID"),
                registrar::header(&authenticated, "Call-ID")
            );
            let expiration = registrar::header(&register, "Expires");
            if expiration == "0" {
                break (register, source);
            }
            // Sofia may retransmit or refresh the accepted registration before withdrawal.
            assert_eq!(expiration, "60");
            socket
                .send_to(
                    registrar::response(&register, 200, false).as_bytes(),
                    source,
                )
                .unwrap();
        };
        socket
            .send_to(
                registrar::response(&withdrawal, 200, false).as_bytes(),
                source,
            )
            .unwrap();
        (packets, first.map(|(delay, _)| delay), periodic_gap)
    });
    // The outer provider lease survives the owning thread and its native TLS.
    thread::spawn(move || {
        let account = retained
            .prepare(&Settings {
                generation: 7,
                expires: 60,
                bind: "127.0.0.1:0",
                next_hop: &address,
                registrar: "sip:registrar.invalid",
                aor: "sip:synthetic@registrar.invalid",
                username: "synthetic",
                password: "test-only",
            })
            .unwrap();
        assert_eq!(account.status().unwrap().state, 0);
        account.activate().unwrap();
        let wait = |state| {
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                account.service().unwrap();
                let status = account.status().unwrap();
                assert_eq!(status.generation, 7);
                if status.state == state {
                    return status;
                }
                assert!(
                    Instant::now() < deadline,
                    "account stalled at state {}",
                    status.state
                );
                thread::sleep(Duration::from_millis(5));
            }
        };
        let registered = wait(2);
        assert_eq!(registered.sip_status, 200);
        assert_eq!(registered.accepted_expires, 60);
        // Include the first periodic keepalive and stop before the next one is due.
        let observe_until = Instant::now() + Duration::from_secs(18);
        while Instant::now() < observe_until {
            account.service().unwrap();
            assert_eq!(account.status().unwrap().state, 2);
            thread::sleep(Duration::from_millis(5));
        }
        account.unregister().unwrap();
        assert_eq!(wait(4).sip_status, 200);
        account.shutdown().unwrap();
        assert_eq!(wait(7).sip_status, 200);
        account.destroy().unwrap();
    })
    .join()
    .unwrap();
    let (packets, first, gap) = registrar.join().unwrap();
    drop(provider);

    eprintln!(
        "SIP_KEEPALIVE_CLOSED options={} packets={} first_delay_ms={} first_gap_ms={} registered_200=true withdrawal_200=true shutdown=true owners_joined=true",
        usize::from(first.is_some()) + usize::from(gap.is_some()),
        packets,
        first.map_or(0, |duration| duration.as_millis()),
        gap.map_or(0, |duration| duration.as_millis()),
    );
    assert!(
        first.is_some_and(|duration| duration < Duration::from_secs(4))
            && gap.is_some_and(
                |duration| (Duration::from_secs(12)..=Duration::from_secs(18)).contains(&duration)
            ),
        "expected an immediate OPTIONS and one periodic OPTIONS about 15 seconds later",
    );
}

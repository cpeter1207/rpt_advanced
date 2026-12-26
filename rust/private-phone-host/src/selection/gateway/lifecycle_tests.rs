//! Registration, retirement, and recovery on the same authenticated socket
//! contract used by the account owner.
use super::*;
use crate::gateway_pcm::tests::account;
use tokio::net::UnixListener as Listener;

#[test]
fn gateway_variants_constrain_registration_and_call_direction_before_io() {
    use Protocol::{Iax2, Sip};
    let registration = PhoneHost::registration_gateway();
    let trial = &registration.endpoint().unwrap().trial;
    assert_eq!(trial.operation(), "register");
    assert!(trial.accepts(Sip) && trial.accepts(Iax2));
    assert!(!trial.can_dial(Sip) && trial.incoming().is_none());
    assert_eq!(
        registration.prepare(vec![row(1), row(2)]),
        Err(Error::Input)
    );

    let check = |host: PhoneHost, op: &str, protocol, incoming, concurrent| {
        let trial = &host.endpoint().unwrap().trial;
        assert_eq!(trial.operation(), op);
        assert!(trial.accepts(protocol));
        assert_eq!(trial.can_dial(protocol), incoming == 0);
        assert_eq!(trial.concurrent_dials(), concurrent);
        assert_eq!(trial.incoming().map_or(0, |(_, n)| n), incoming);
        let other = if protocol == Sip { Iax2 } else { Sip };
        assert_eq!(host.prepare(vec![account(1, other)]), Err(Error::Input));
    };
    check(
        PhoneHost::outbound_gateway(),
        "register_outbound_sip",
        Sip,
        0,
        false,
    );
    check(
        PhoneHost::concurrent_sip_gateway(),
        "register_outbound_sip_concurrent",
        Sip,
        0,
        true,
    );
    check(
        PhoneHost::outbound_iax_gateway(),
        "register_outbound_iax2",
        Iax2,
        0,
        false,
    );
    check(
        PhoneHost::incoming_gateway(Sip, Arc::new(drop)),
        "register_incoming_sip",
        Sip,
        1,
        false,
    );
    check(
        PhoneHost::incoming_gateway(Iax2, Arc::new(drop)),
        "register_incoming_iax2",
        Iax2,
        1,
        false,
    );
    check(
        PhoneHost::incoming_sip_pair_gateway(Arc::new(drop)),
        "register_incoming_sip_pair",
        Sip,
        2,
        false,
    );
    assert_eq!(
        registration_frame(&row(1), &json!({}), trial, &mut [])
            .unwrap_err()
            .kind(),
        ErrorKind::WriteZero
    );
}

fn listener() -> (Endpoint, Listener) {
    let (host, listener, _) = host_fixture(Arc::new(drop));
    listener.set_nonblocking(true).unwrap();
    let owner = host.endpoint().unwrap().clone();
    (owner, Listener::from_std(listener).unwrap())
}

async fn hello(listener: &Listener, uid: u32, greeting: Value) -> Channel<LIMIT> {
    let (stream, _) = listener.accept().await.unwrap();
    let mut peer = Channel::negotiate(stream, uid).await.unwrap();
    peer.send(&greeting).await.unwrap();
    peer
}

async fn register(listener: &Listener, owner: &Endpoint) -> (Channel<LIMIT>, Value) {
    let greeting = json!({"worker":Uuid::new_v4().to_string()});
    let mut peer = hello(listener, owner.uid, greeting).await;
    let request = peer.receive().await.unwrap();
    assert_eq!(request["op"], owner.trial.operation());
    let grant = request["grant"].clone();
    peer.send(&json!({"state":"registered","grant":grant}))
        .await
        .unwrap();
    (peer, grant)
}

fn selection(next: Option<Arc<PreparedAccount>>) -> (Request, Receiver<Result<(), Error>>) {
    let (result, reply) = mpsc::sync_channel(1);
    let request = Request::Select {
        rows: next
            .into_iter()
            .map(|row| (row.account_id().to_string(), row))
            .collect(),
        #[cfg(feature = "native-fixtures")]
        providers: crate::selection::Providers::default(),
        result,
    };
    (request, reply)
}

fn dial(lease: Uuid) -> (Request, Receiver<DialReply>) {
    let (result, reply) = mpsc::sync_channel(1);
    let row = row(1);
    let request = Request::Dial {
        lease,
        port: row.port_id().to_string(),
        account: row.account_id().to_string(),
        generation: 1,
        destination: "742".into(),
        progress: Arc::default(),
        cancel: Arc::default(),
        result,
    };
    (request, reply)
}

#[tokio::test]
async fn recovery_aborts_on_stop_reselection_or_listener_change() {
    let (owner, listener) = listener();
    let stop = AtomicBool::new(true);
    stopped(&stop).await;
    for cause in ["stop", "reselect", "listener"] {
        let (tx, requests) = mpsc::channel();
        let (mut old, _peer) = session_pair().await;
        assert_eq!(
            owner.require_listener(&old).unwrap_err().kind(),
            ErrorKind::NotConnected
        );
        if cause != "listener" {
            old.listener = owner.listener().unwrap();
        }
        if cause == "reselect" {
            tx.send(selection(None).0).unwrap();
        }
        stop.store(cause == "stop", Ordering::Release);
        assert!(matches!(
            owner.recover(owner.station, old, &stop, &requests).await,
            Err(error) if error.kind() == ErrorKind::Interrupted
        ));
    }
    drop(listener);
    std::fs::remove_file(owner.path).unwrap();
}

#[tokio::test]
async fn recovery_never_resends_credentials_to_an_unidentified_or_reused_owner() {
    let (owner, listener) = listener();
    for greeting in [
        json!({"worker":Uuid::nil().to_string()}),
        json!({"worker":Uuid::new_v4().to_string(),"extra":true}),
        json!({"worker":Uuid::from_u128(1).to_string()}),
    ] {
        let (mut old, _peer) = session_pair().await;
        old.listener = owner.listener().unwrap();
        let (_tx, requests) = mpsc::channel();
        let stop = AtomicBool::new(false);
        let scenario = async {
            let (result, mut peer) = tokio::join!(
                owner.recover(owner.station, old, &stop, &requests),
                hello(&listener, owner.uid, greeting)
            );
            assert!(matches!(result, Err(e) if e.kind() == ErrorKind::InvalidData));
            assert!(peer.receive().await.is_err());
        };
        timeout(EXCHANGE, scenario).await.unwrap();
    }
    std::fs::remove_file(owner.path).unwrap();
}

#[tokio::test]
async fn recovery_stops_after_four_interrupted_pregrant_connections() {
    let (owner, listener) = listener();
    let (mut old, _peer) = session_pair().await;
    old.listener = owner.listener().unwrap();
    let (_tx, requests) = mpsc::channel();
    let stop = AtomicBool::new(false);
    let attempts = async {
        for _ in 0..4 {
            let (stream, _) = listener.accept().await.unwrap();
            let peer = Channel::<LIMIT>::negotiate(stream, owner.uid)
                .await
                .unwrap();
            drop(peer);
        }
    };
    // Real 250/2000/6000/15000 ms retry schedule. No fifth handshake.
    let (result, ()) = timeout(Duration::from_secs(30), async {
        tokio::join!(
            owner.recover(owner.station, old, &stop, &requests),
            attempts
        )
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(e) if e.kind() == ErrorKind::TimedOut));
    std::fs::remove_file(owner.path).unwrap();
}

#[tokio::test]
async fn only_confirmed_replacement_can_retry_an_interrupted_initial_handshake() {
    let (owner, listener) = listener();
    let mut live = None;
    let select = |id| Some(Arc::new(row(id)));
    let interrupt = async {
        let (stream, _) = listener.accept().await.unwrap();
        drop(
            Channel::<LIMIT>::negotiate(stream, owner.uid)
                .await
                .unwrap(),
        );
    };
    let (result, ()) = tokio::join!(
        owner.apply(owner.station, &mut live, select(1), false),
        interrupt
    );
    assert_eq!(result.unwrap_err().kind(), ErrorKind::UnexpectedEof);
    assert!(live.is_none());

    for refused in [false, true] {
        let (result, (mut old, grant)) = tokio::join!(
            owner.apply(owner.station, &mut live, select(1), false),
            register(&listener, &owner)
        );
        result.unwrap();
        let change = async {
            let command = old.receive().await.unwrap();
            assert_eq!(command, json!({"op":"withdraw","grant":grant}));
            old.send(&json!({"grant":grant,"state":"withdrawn"}))
                .await
                .unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut peer = Channel::<LIMIT>::negotiate(stream, owner.uid)
                .await
                .unwrap();
            if refused {
                peer.send(&json!({"worker":Uuid::nil().to_string()}))
                    .await
                    .unwrap();
                return None;
            }
            drop(peer);
            Some(register(&listener, &owner).await)
        };
        let (result, replacement) = timeout(EXCHANGE * 2, async {
            tokio::join!(
                owner.apply(owner.station, &mut live, select(2), false),
                change
            )
        })
        .await
        .unwrap();
        if let Some((_peer, next)) = replacement {
            result.unwrap();
            assert_eq!(next["account_id"], row(2).account_id().to_string());
            assert_eq!(live.take().unwrap().grant, next);
        } else {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidData);
            assert!(live.is_none());
        }
    }
    std::fs::remove_file(owner.path).unwrap();
}

fn start(
    owner: &Endpoint,
    direct_account: bool,
) -> (SyncSender<Request>, thread::JoinHandle<Result<(), Error>>) {
    let (tx, rx) = mpsc::sync_channel(1);
    let owner = owner.clone();
    let worker = thread::spawn(move || {
        if direct_account {
            owner.serve_account(rx, Arc::default(), Observed::default())
        } else {
            owner.serve(rx, Arc::default(), Observed::default())
        }
    });
    (tx, worker)
}

#[tokio::test]
async fn a_rejected_policy_can_observe_the_previous_row_but_an_uncertain_one_retires() {
    let (owner, listener) = listener();
    let (tx, worker) = start(&owner, true);
    let old = Arc::new(row(1));
    let (initial, result) = selection(Some(Arc::clone(&old)));
    tx.send(initial).unwrap();
    let (mut peer, grant) = timeout(EXCHANGE, register(&listener, &owner))
        .await
        .unwrap();
    assert_eq!(result.recv_timeout(EXCHANGE), Ok(Ok(())));
    let lease = owner.lease().unwrap();
    let edit = || {
        Arc::new(
            PreparedAccount::copy(AccountRow {
                port_id: [1; 16],
                account_id: [17; 16],
                generation: 1,
                protocol: Protocol::Sip,
                server: "127.0.0.1",
                port: 5060,
                username: "fixture",
                credential: b"fake-test-only",
                jitter_ms: [20, 60, 100],
            })
            .unwrap(),
        )
    };
    for (row, state, accepted) in [
        (edit(), "policy_rejected", false),
        (old, "registered", true),
        (edit(), "unconfirmed", false),
    ] {
        let (select, result) = selection(Some(row));
        tx.send(select).unwrap();
        let request = timeout(EXCHANGE, peer.receive()).await.unwrap().unwrap();
        assert_eq!(request["grant"], grant);
        if accepted {
            assert_eq!(request["op"], "observe");
        } else {
            assert_eq!(request["op"]["policy"]["jitter_ms"], json!([20, 60, 100]));
        }
        peer.send(&json!({"grant":grant,"state":state}))
            .await
            .unwrap();
        let outcome = result.recv_timeout(EXCHANGE).unwrap();
        if accepted {
            assert_eq!(outcome, Ok(()));
            assert_eq!(owner.lease().unwrap(), lease);
        } else {
            assert_eq!(outcome, Err(Error::Provider));
            assert!(owner.lease().unwrap().is_nil());
        }
    }
    drop(tx);
    assert_eq!(worker.join().unwrap(), Err(Error::Provider));
    std::fs::remove_file(owner.path).unwrap();
}

#[tokio::test]
async fn outgoing_owner_checks_each_identity_before_dial_and_renews_without_incoming_polls() {
    let (mut owner, listener) = listener();
    owner.trial = Trial::Outbound(Protocol::Sip);
    let (tx, worker) = start(&owner, false);
    let (initial, result) = selection(Some(Arc::new(row(1))));
    tx.send(initial).unwrap();
    let (mut peer, grant) = timeout(EXCHANGE, register(&listener, &owner))
        .await
        .unwrap();
    assert_eq!(result.recv_timeout(EXCHANGE), Ok(Ok(())));
    let lease = owner.lease_for(&row(1).account_id().to_string()).unwrap();
    assert_eq!(lease.to_string(), grant["request_id"]);
    for field in ["lease", "generation", "port", "account", "cancel"] {
        let (mut request, reply) = dial(lease);
        let Request::Dial {
            lease,
            generation,
            port,
            account,
            cancel,
            ..
        } = &mut request
        else {
            unreachable!()
        };
        match field {
            "lease" => *lease = Uuid::new_v4(),
            "generation" => *generation += 1,
            "port" => *port = row(2).port_id().to_string(),
            "account" => *account = row(2).account_id().to_string(),
            _ => cancel.store(true, Ordering::Release),
        }
        tx.send(request).unwrap();
        assert!(matches!(
            reply.recv_timeout(EXCHANGE),
            Ok(DialReply::Final(Err(Error::Retired)))
        ));
    }
    let observation = timeout(Duration::from_secs(8), peer.receive())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(observation, json!({"grant":grant,"op":"observe"}));
    peer.send(&json!({"grant":grant,"state":"withdrawn"}))
        .await
        .unwrap();
    drop(tx);
    assert_eq!(worker.join().unwrap(), Err(Error::Provider));
    assert!(owner.lease().unwrap().is_nil());
    std::fs::remove_file(owner.path).unwrap();
}

/// A pending dial belongs to a particular registration lease even when the
/// selected port, account and generation are byte-for-byte identical.
#[test]
fn a_resumed_account_does_not_inherit_an_unsent_dial() {
    let (host, listener, path) = host_fixture(Arc::new(drop));
    let (events, history) = mpsc::channel();
    let actor = thread::spawn(move || {
        for _ in 0..2 {
            fake_worker(listener.accept().unwrap().0, events.clone());
        }
    });
    select(&host, vec![row(1)]);
    let mut pending = host.begin_dial([1; 16], [17; 16], 1, "742").unwrap();
    select(&host, vec![]);
    select(&host, vec![row(1)]);
    assert_eq!(host.observe(&[1; 16], &[17; 16], 1), Ok(2));
    assert!(matches!(pending.poll(&host), Err(Error::Retired)));
    drop(pending);
    select(&host, vec![]);
    assert_eq!(host.stop_within(EXCHANGE), Ok(true));
    actor.join().unwrap();
    let ops: Vec<_> = history.iter().map(|(_, op)| op).collect();
    assert_eq!(ops, ["register", "withdraw", "register", "withdraw"]);
    std::fs::remove_file(path).unwrap();
}

// Incoming observation remains live even with a pending station mailbox.
async fn next_dial(peer: &mut Channel<LIMIT>) -> Value {
    timeout(EXCHANGE, async {
        loop {
            let request = peer.receive().await.unwrap();
            if request["op"].get("poll").is_none() {
                return request;
            }
            peer.send(&session_tests::response(&request, "poll", "idle"))
                .await
                .unwrap();
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_deferred_dial_keeps_its_exact_grant_and_order_until_the_mailbox_drains() {
    let (owner, listener) = listener();
    let (tx, rx) = mpsc::sync_channel(1);
    let observed = Observed::default();
    let seen = Arc::clone(&observed);
    let child = owner.clone();
    let worker = thread::spawn(move || child.serve(rx, Arc::default(), seen));
    let (initial, result) = selection(Some(Arc::new(row(1))));
    tx.send(initial).unwrap();
    let (mut peer, grant) = timeout(EXCHANGE, register(&listener, &owner))
        .await
        .unwrap();
    assert_eq!(result.recv_timeout(EXCHANGE), Ok(Ok(())));
    let lease = owner.lease_for(&row(1).account_id().to_string()).unwrap();

    let submit = |number: &str| {
        let (mut request, reply) = dial(lease);
        if let Request::Dial { destination, .. } = &mut request {
            *destination = number.to_string();
        }
        tx.send(request).unwrap();
        reply
    };
    let first = submit("701");
    let pending = next_dial(&mut peer).await;
    assert_eq!(pending["op"]["dial"]["destination"], "701");
    // The first request awaits this reply, the second occupies the account,
    // the third the dispatcher, and the fourth the single station mailbox.
    let rest = [submit("702"), submit("703"), submit("704")];
    assert!(matches!(
        tx.try_send(dial(lease).0),
        Err(mpsc::TrySendError::Full(_))
    ));
    // Wait for a fresh status publication while the account is still full.
    let previous = std::mem::take(&mut *observed.lock().unwrap());
    assert_eq!(previous.len(), 1);
    timeout(EXCHANGE, async {
        while observed.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(*observed.lock().unwrap(), previous);
    peer.send(&session_tests::response(&pending, "dial", "refused"))
        .await
        .unwrap();
    let retired = |reply: Receiver<DialReply>| {
        assert!(matches!(
            reply.recv_timeout(EXCHANGE),
            Ok(DialReply::Final(Err(Error::Retired)))
        ));
    };
    retired(first);
    for (number, reply) in ["702", "703", "704"].into_iter().zip(rest) {
        let request = next_dial(&mut peer).await;
        assert_eq!(request["grant"], grant);
        assert_eq!(request["op"]["dial"]["destination"], number);
        peer.send(&session_tests::response(&request, "dial", "refused"))
            .await
            .unwrap();
        retired(reply);
    }
    drop(tx);
    assert_eq!(worker.join().unwrap(), Ok(()));
    std::fs::remove_file(owner.path).unwrap();
}

#[tokio::test]
async fn an_interrupted_attempt_recovers_only_the_registration_never_the_dial() {
    for advance in [false, true] {
        for disconnected in [false, true] {
            let (mut owner, listener) = listener();
            owner.trial = Trial::ConcurrentSip;
            let (tx, worker) = start(&owner, false);
            let (initial, selected) = selection(Some(Arc::new(row(1))));
            tx.send(initial).unwrap();
            let (mut peer, grant) = timeout(EXCHANGE, register(&listener, &owner))
                .await
                .unwrap();
            assert_eq!(selected.recv_timeout(EXCHANGE), Ok(Ok(())));
            let lease = owner.lease().unwrap();
            let (request, result) = dial(lease);
            tx.send(request).unwrap();
            let attempt = timeout(EXCHANGE, peer.receive()).await.unwrap().unwrap();
            assert_eq!(attempt["op"]["dial"]["destination"], "742");
            if advance {
                let _pair = session_tests::provisional(&mut peer, &attempt).await;
                let next = timeout(EXCHANGE, peer.receive()).await.unwrap().unwrap();
                assert_eq!(next["op"]["advance"]["cancel"], false);
            }
            if !disconnected {
                peer.send(&json!({"state":"ringing"})).await.unwrap();
            }
            drop(peer);
            if disconnected {
                let (mut replacement, next) = timeout(EXCHANGE, register(&listener, &owner))
                    .await
                    .unwrap();
                assert_ne!(grant["request_id"], next["request_id"]);
                assert_eq!(grant["account_id"], next["account_id"]);
                timeout(EXCHANGE, async {
                    while owner.lease().unwrap().to_string() != next["request_id"] {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                let (withdraw, done) = selection(None);
                tx.send(withdraw).unwrap();
                let command = replacement.receive().await.unwrap();
                assert_eq!(command, json!({"grant":next,"op":"withdraw"}));
                replacement
                    .send(&json!({"grant":next,"state":"withdrawn"}))
                    .await
                    .unwrap();
                assert_eq!(done.recv_timeout(EXCHANGE), Ok(Ok(())));
            }
            drop(tx);
            if disconnected {
                assert_eq!(worker.join().unwrap(), Ok(()));
            } else {
                assert_eq!(worker.join().unwrap(), Err(Error::Provider));
            }
            if disconnected && !advance {
                assert!(matches!(
                    result.try_recv(),
                    Ok(DialReply::Final(Err(Error::Retired)))
                ));
            }
            assert!(matches!(result.try_recv(), Err(TryRecvError::Disconnected)));
            std::fs::remove_file(owner.path).unwrap();
        }
    }
}

#[tokio::test]
async fn incoming_only_owner_denies_origination_and_replaces_a_lost_poll() {
    let (mut owner, listener) = listener();
    owner.trial = Trial::Incoming(Protocol::Sip, Arc::new(drop));
    let (tx, worker) = start(&owner, false);
    let (initial, selected) = selection(Some(Arc::new(row(1))));
    tx.send(initial).unwrap();
    let (mut peer, grant) = timeout(EXCHANGE, register(&listener, &owner))
        .await
        .unwrap();
    assert_eq!(selected.recv_timeout(EXCHANGE), Ok(Ok(())));
    let (request, reply) = dial(owner.lease().unwrap());
    tx.send(request).unwrap();
    assert!(matches!(
        reply.recv_timeout(EXCHANGE),
        Ok(DialReply::Final(Err(Error::Retired)))
    ));
    let poll = timeout(EXCHANGE, peer.receive()).await.unwrap().unwrap();
    assert_eq!(poll["grant"], grant);
    assert!(poll["op"].get("poll").is_some());
    drop(peer);

    let (mut peer, next) = timeout(EXCHANGE, register(&listener, &owner))
        .await
        .unwrap();
    assert_ne!(next["worker"], grant["worker"]);
    let poll = timeout(EXCHANGE, peer.receive()).await.unwrap().unwrap();
    assert_eq!(poll["grant"], next);
    assert!(poll["op"].get("poll").is_some());
    drop(tx);
    peer.send(&session_tests::response(&poll, "poll", "idle"))
        .await
        .unwrap();
    assert_eq!(worker.join().unwrap(), Ok(()));
    assert!(owner.lease().unwrap().is_nil());
    std::fs::remove_file(owner.path).unwrap();
}

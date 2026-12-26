//! The process incarnation is part of a queued dial's authority even when
//! native account generation numbers repeat after a crash.
use super::super::pcm_grant;
use super::super::{
    account,
    adoption_tests::{config, deny},
    tests::{accept, listener},
};
use super::*;
use rptadv_echo_ipc::{Observation, Reply, decode};
use std::os::fd::AsFd;

fn row() -> Arc<Account> {
    let mut result = None;
    config(5198, |raw| {
        result = Some(unsafe { account::capture(raw) }.unwrap().1)
    });
    result.unwrap()
}

#[tokio::test]
async fn reject_cancelled_stale_busy_and_offline_selections_before_contact() {
    let mut owner = Owner::new(Gateway::systemd().unwrap(), Visible::default(), deny);
    let key = row().key;
    let worker = Uuid::new_v4();
    let closing = Arc::default();
    let dial = || Dial {
        key,
        generation: 1,
        worker,
        remote: 123456,
        reply: mpsc::sync_channel(1).0,
        cancelled: Arc::default(),
    };
    owner.listen(&closing).await.unwrap();
    owner.dial(dial()).await.unwrap();
    let evicted = dial();
    evicted.cancelled.store(true, Ordering::Release);
    owner.dial(evicted).await.unwrap();
    owner.next = Some(BTreeMap::new());
    owner.dial(dial()).await.unwrap();
    owner.next = None;
    for (generation, registered, fresh) in [(1, 0, 0), (1, 0, 1), (1, 1, 0), (2, 1, 1)] {
        let info = echo::AccountObservation {
            generation,
            registered,
            fresh,
            ..Default::default()
        };
        owner
            .visible
            .lock()
            .unwrap()
            .insert(key.port, (key, info, worker));
        owner.dial(dial()).await.unwrap();
        if generation == 1 {
            owner.listen(&closing).await.unwrap();
        }
    }
    owner
        .dial(Dial {
            worker: Uuid::new_v4(),
            ..dial()
        })
        .await
        .unwrap();
    owner
        .dial(Dial {
            key: Binding {
                version: Uuid::new_v4(),
                ..key
            },
            ..dial()
        })
        .await
        .unwrap();
    // A staged account is not observed or replayed before publication.
    owner.gateway.path = std::env::temp_dir().join(Uuid::new_v4().to_string());
    owner.active.insert(key.port, row());
    owner.next = Some(owner.active.clone());
    let (tx, rx) = mpsc::sync_channel(1);
    let (calls, requests) = mpsc::sync_channel(1);
    let (reply, waiting) = mpsc::sync_channel(1);
    calls.send(Dial { reply, ..dial() }).unwrap();
    let visible = owner.visible.clone();
    let monitor = async {
        while matches!(waiting.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            tokio::task::yield_now().await;
        }
        assert!(!visible.lock().unwrap().is_empty());
        drop(tx);
    };
    tokio::join!(owner.run(rx, requests, closing), monitor);
}

#[tokio::test]
async fn reverse_refused_candidate_and_remove_selected_account_before_withdrawal() {
    let (gateway, listener, path) = listener().await;
    let account = row();
    let key = account.key;
    let closing = Arc::<AtomicBool>::default();
    let server = async {
        let mut ch = accept(&listener, Uuid::new_v4()).await;
        let mut starts = vec![];
        loop {
            let (request, _) = decode(&ch.receive_bytes().await.unwrap()).unwrap();
            let mut r = Reply {
                grant: request.grant,
                status: Status::Accepted,
                observation: None,
            };
            let done = matches!(request.op, Operation::Withdraw);
            match request.op {
                Operation::Begin { basis, attempt } => starts.push((basis, attempt)),
                Operation::Row { attempt: 2, .. } => r.status = Status::Refused,
                Operation::Observe(k) => {
                    assert!(k == key);
                    r.status = Status::Observed;
                    r.observation = Some(Observation {
                        text: None,
                        native: None,
                        generation: 1,
                        state: 1,
                        registered: false,
                        fresh: false,
                        available: false,
                        endpoint: None,
                        connected: None,
                        finish: None,
                    });
                }
                Operation::Row { .. } | Operation::Step { .. } | Operation::Withdraw => {}
                _ => panic!("offline account requested a call"),
            }
            ch.send(&r).await.unwrap();
            if done {
                break;
            }
        }
        assert_eq!(starts, [(0, 1), (1, 2), (1, 3), (3, 4)]);
    };
    let client = async {
        let mut owner = Owner::new(gateway, Visible::default(), deny);
        for (id, role) in [(1, 1), (2, 2), (3, 2), (4, 3)] {
            let prepare = owner.transition(id, 1, vec![(role, account.clone())]).await;
            if id == 2 {
                assert_eq!(prepare.unwrap_err().kind(), ErrorKind::PermissionDenied);
                owner.transition(id, 3, vec![]).await.unwrap();
            } else {
                prepare.unwrap();
                owner.transition(id, 2, vec![]).await.unwrap();
            }
            owner.transition(id, 4, vec![]).await.unwrap();
            if id < 4 {
                owner.observe(&closing).await.unwrap();
                assert_eq!(owner.visible.lock().unwrap().len(), 1);
            }
        }
        assert!(owner.session.is_none());
        assert!(owner.active.is_empty() && owner.visible.lock().unwrap().is_empty());
    };
    tokio::join!(server, client);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn pending_endpoint_cannot_outlive_shutdown_or_account_generation() {
    use rptadv_echo_ipc::{Decision, Identity, Proposal};
    for issue in ["before", "after", "generation", "absent", "wrong-worker"] {
        let (gateway, listener, path) = listener().await;
        let closing = Arc::<AtomicBool>::default();
        let worker = Uuid::new_v4();
        let account = row();
        let key = account.key;
        let server = async {
            let mut channel = accept(&listener, worker).await;
            let (request, _) = decode(&channel.receive_bytes().await.unwrap()).unwrap();
            let grant = request.grant;
            let call = match request.op {
                Operation::Listen {
                    key,
                    generation,
                    endpoint,
                    expires,
                } => Call {
                    key,
                    generation,
                    endpoint,
                    expires,
                    inbound: true,
                    remote: 123456,
                },
                Operation::Call(call) => call,
                _ => panic!("unrelated operation"),
            };
            if issue == "before" {
                closing.store(true, Ordering::Release);
            }
            channel
                .send(&Proposal {
                    grant,
                    call,
                    peer: (issue != "absent").then(|| Identity {
                        text: false,
                        node: 123456,
                        callsign: "N0CALL".into(),
                        source: Some("127.0.0.2:5199".parse().unwrap()),
                        generation: 1,
                    }),
                })
                .await
                .unwrap();
            if issue == "absent" {
                return;
            }
            let choice: Decision =
                serde_json::from_slice(&channel.receive_bytes().await.unwrap()).unwrap();
            assert_eq!(choice.allow, matches!(issue, "after" | "generation"));
            let socket = channel.as_ref();
            let _hold = if choice.allow {
                Some(
                    socket
                        .async_io(tokio::io::Interest::READABLE, || {
                            super::super::tests::sdk()
                                .accept_offer(socket.as_fd(), &pcm_grant(call, grant))
                        })
                        .await
                        .unwrap(),
                )
            } else {
                None
            };
            if issue == "after" {
                closing.store(true, Ordering::Release);
            }
            channel
                .send(&Reply {
                    grant,
                    status: if choice.allow {
                        Status::Accepted
                    } else {
                        Status::Refused
                    },
                    observation: None,
                })
                .await
                .unwrap();
            if issue == "generation" {
                let (request, _) = decode(&channel.receive_bytes().await.unwrap()).unwrap();
                assert!(matches!(request.op, Operation::Observe(_)));
                channel
                    .send(&Reply {
                        grant: request.grant,
                        status: Status::Observed,
                        observation: Some(Observation {
                            text: None,
                            native: None,
                            generation: 2,
                            state: 1,
                            available: true,
                            fresh: true,
                            registered: true,
                            finish: None,
                            endpoint: None,
                            connected: None,
                        }),
                    })
                    .await
                    .unwrap();
            }
        };
        let client = async {
            let mut owner = Owner::new(gateway, Visible::default(), deny);
            owner.reconnect().await.unwrap();
            let observation = echo::AccountObservation {
                generation: 1,
                fresh: 1,
                registered: 1,
                ..Default::default()
            };
            owner.visible.lock().unwrap().insert(
                key.port,
                (
                    key,
                    observation,
                    if issue == "wrong-worker" {
                        Uuid::new_v4()
                    } else {
                        worker
                    },
                ),
            );
            let dial = || Dial {
                key,
                generation: 1,
                worker,
                remote: 123456,
                reply: mpsc::sync_channel(1).0,
                cancelled: Arc::default(),
            };
            if issue == "absent" {
                owner.dial(dial()).await.unwrap();
                assert!(owner.live.is_empty());
                return;
            }
            owner.listen(&closing).await.unwrap();
            if let Some(admission) = owner.admitting.take() {
                admission.await.unwrap();
            }
            if issue == "generation" {
                owner.dial(dial()).await.unwrap();
                owner.active.insert(key.port, account);
                assert!(owner.observe(&closing).await.is_err());
                owner.live.values().next().unwrap().lease.revoke();
                owner.active.clear();
                let (tx, rx) = mpsc::sync_channel(1);
                drop(tx);
                owner
                    .run(rx, mpsc::sync_channel(1).1, closing.clone())
                    .await;
            }
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(server, client);
        })
        .await
        .unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[tokio::test]
async fn lost_session_does_not_turn_a_queued_call_into_a_new_connection() {
    let account = row();
    let key = account.key;
    let worker = Uuid::new_v4();
    let visible = Visible::default();
    let closing = Arc::<AtomicBool>::default();
    let mut owner = Owner::new(Gateway::systemd().unwrap(), visible.clone(), deny);
    owner.admitting = Some(tokio::spawn(std::future::pending()));
    owner.listen(&closing).await.unwrap();
    owner.admitting.take().unwrap().abort();
    owner.opened = true;
    assert_eq!(
        owner.transition(1, 3, vec![]).await.unwrap_err().kind(),
        ErrorKind::NotConnected
    );
    visible.lock().unwrap().insert(
        key.port,
        (
            key,
            echo::AccountObservation {
                generation: 1,
                fresh: 1,
                registered: 1,
                ..Default::default()
            },
            worker,
        ),
    );
    let (tx, rx) = mpsc::sync_channel(1);
    let (calls, requests) = mpsc::sync_channel(1);
    let (reply, waiting) = mpsc::sync_channel(1);
    calls
        .send(Dial {
            key,
            generation: 1,
            worker,
            remote: 123456,
            reply,
            cancelled: Arc::default(),
        })
        .unwrap();
    let monitor = async {
        while matches!(waiting.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            tokio::task::yield_now().await;
        }
        drop(tx);
    };
    tokio::join!(owner.run(rx, requests, closing), monitor);
    assert!(visible.lock().unwrap().is_empty());
}

#[tokio::test]
async fn exact_native_identity_and_lease_are_required_on_each_observation() {
    use super::super::{Attachment, Endpoint, Grant, Identity};
    let account = row();
    let key = account.key;
    let mut issues = vec![
        "other-id",
        "other-generation",
        "inspect-denied",
        "renew-lost",
        "renew-denied",
        "changed-grant",
        "no-peer-snapshot",
        "stalled-release",
        "invalid-release",
        "confirmed-release",
    ];
    issues.extend([
        "account:abi_version",
        "account:struct_size",
        "account:transport",
        "account:generation",
        "account:node_number",
        "account:state",
        "account:fresh",
        "account:registered",
        "account:available",
    ]);
    issues.extend([
        "peer:abi_version",
        "peer:struct_size",
        "peer:transport",
        "peer:state",
        "peer:first_cause",
        "peer:codec",
        "peer:raw_receiving",
        "peer:selected",
    ]);
    for issue in issues {
        let (gateway, listener, path) = listener().await;
        let worker = Uuid::new_v4();
        let grant = Grant {
            station: gateway.station,
            worker,
            sequence: 7,
        };
        let endpoint = Uuid::new_v4();
        let attachment = Attachment {
            endpoint,
            sequence: grant.sequence,
        };
        let mut status = echo::AccountObservation {
            struct_size: size_of::<echo::AccountObservation>() as u32,
            abi_version: 1,
            state: 1,
            generation: 1,
            node_number: account.settings.node_number,
            ..Default::default()
        };
        status.directory_operations = 42;
        let server = async {
            let mut ch = accept(&listener, worker).await;
            while let Ok(bytes) = ch.receive_bytes().await {
                let (request, _) = decode(&bytes).unwrap();
                let mut observed = Observation {
                    endpoint: None,
                    generation: 1,
                    state: 1,
                    registered: false,
                    fresh: false,
                    available: false,
                    connected: None,
                    finish: None,
                    text: None,
                    native: None,
                };
                let mut reply = Reply {
                    grant: request.grant,
                    status: Status::Observed,
                    observation: None,
                };
                match request.op {
                    Operation::Observe(_) => {
                        let mut record = serde_json::to_value(status).unwrap();
                        if let Some(field) = issue.strip_prefix("account:") {
                            record[field] = 999.into();
                        }
                        observed.native = Some(record);
                    }
                    Operation::Inspect { attachment: id, .. } => {
                        assert!(id == attachment);
                        observed.endpoint = Some(if issue == "other-id" {
                            Attachment { sequence: 11, ..id }
                        } else {
                            id
                        });
                        observed.generation = if issue == "other-generation" { 2 } else { 1 };
                        if issue == "inspect-denied" {
                            reply.status = Status::Refused;
                        }
                        let mut record = serde_json::to_value(echo::PeerObservation {
                            abi_version: 1,
                            struct_size: size_of::<echo::PeerObservation>() as u32,
                            ..Default::default()
                        })
                        .unwrap();
                        if let Some(field) = issue.strip_prefix("peer:") {
                            record[field] = 999.into();
                        }
                        observed.native = (issue != "no-peer-snapshot").then_some(record);
                    }
                    Operation::Renew { .. } => {
                        if issue == "renew-lost" {
                            break;
                        }
                        reply.status = if issue == "renew-denied" {
                            Status::Refused
                        } else {
                            Status::Accepted
                        };
                    }
                    Operation::Release(id) => {
                        assert!(id == attachment);
                        if issue == "stalled-release" {
                            // No receipt. The controller must drop the channel and the
                            // host handle must be unusable throughout this wait.
                            assert!(ch.receive_bytes().await.is_err());
                            break;
                        }
                        observed.endpoint = Some(id);
                        observed.generation = 2;
                        if issue == "confirmed-release" {
                            observed.generation = 1;
                            observed.native = Some(
                                serde_json::to_value(echo::PeerObservation {
                                    abi_version: 1,
                                    struct_size: size_of::<echo::PeerObservation>() as u32,
                                    state: 3,
                                    first_cause: 2,
                                    ..Default::default()
                                })
                                .unwrap(),
                            );
                        }
                    }
                    Operation::Withdraw => reply.status = Status::Accepted,
                    _ => panic!("unexpected progress for {issue}"),
                }
                if reply.status == Status::Observed {
                    reply.observation = Some(observed)
                }
                ch.send(&reply).await.unwrap();
            }
        };
        let client = async {
            let mut owner = Owner::new(gateway, Visible::default(), deny);
            owner.reconnect().await.unwrap();
            owner.renew(attachment).await.unwrap();
            owner.active.insert(key.port, account.clone());
            owner
                .visible
                .lock()
                .unwrap()
                .insert(key.port, (key, status, worker));
            let call = Call {
                key,
                generation: 1,
                remote: 123456,
                inbound: false,
                endpoint,
                expires: super::super::tests::sdk().now_ns() + 30_000_000_000,
            };
            let (a, b) = tokio::net::UnixStream::pair().unwrap();
            let wire = pcm_grant(call, grant);
            let offer = super::super::tests::sdk().offer(a.as_fd(), &wire).unwrap();
            let _hold = super::super::tests::sdk()
                .accept_offer(b.as_fd(), &wire)
                .unwrap();
            let (mut local, mut audio) = offer.confirm().unwrap();
            let window = local.claim_lease(&mut audio).unwrap();
            let events = local.open_events().unwrap();
            let peer = owner.attach(
                call,
                Endpoint {
                    sdk: super::super::tests::sdk(),
                    attachment,
                    grant: wire,
                    window,
                    pump: local,
                    audio,
                    events,
                    identity: Identity {
                        text: false,
                        node: call.remote,
                        generation: 1,
                        callsign: "N0CALL".into(),
                        source: None,
                    },
                },
            );
            for different in [true, false] {
                let mut target = key;
                if different {
                    target.account = Uuid::new_v4();
                }
                owner
                    .dial(Dial {
                        key: target,
                        generation: 1,
                        worker,
                        remote: 123456,
                        reply: mpsc::sync_channel(1).0,
                        cancelled: Arc::default(),
                    })
                    .await
                    .unwrap();
            }
            if issue.ends_with("-release") {
                owner.live.get(&attachment).unwrap().lease.revoke();
                assert!(!peer.current());
                let (tx, rx) = mpsc::sync_channel(1);
                drop(tx);
                tokio::time::timeout(
                    Duration::from_secs(1),
                    owner.run(rx, mpsc::sync_channel(1).1, Arc::default()),
                )
                .await
                .unwrap();
                assert!(!peer.current());
                let cause = if issue == "confirmed-release" { 2 } else { 0 };
                assert_eq!(unsafe { peer.snapshot() }.first_cause, cause);
                return;
            }
            if issue == "changed-grant" {
                owner.live.get_mut(&attachment).unwrap().grant.endpoint =
                    *Uuid::new_v4().as_bytes();
            }
            let response = owner.observe(&Arc::default()).await;
            if matches!(
                issue,
                "inspect-denied" | "renew-denied" | "changed-grant" | "no-peer-snapshot"
            ) {
                response.unwrap();
                assert_eq!(peer.current(), issue == "no-peer-snapshot");
                assert_eq!(
                    owner.visible.lock().unwrap()[&key.port]
                        .1
                        .directory_operations,
                    42
                );
            } else {
                assert!(response.is_err(), "accepted {issue}")
            }
            drop(peer);
            owner.renew(attachment).await.unwrap();
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(server, client);
        })
        .await
        .unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn a_terminal_report_cannot_grant_a_call_or_transport_queued_work() {
    use super::super::{Attachment, Finish};
    let id = Attachment {
        endpoint: Uuid::new_v4(),
        sequence: 7,
    };
    let report = || Observation {
        endpoint: Some(id),
        generation: 1,
        state: 1,
        registered: false,
        fresh: false,
        available: false,
        connected: None,
        finish: None,
        text: None,
        native: Some(
            serde_json::to_value(echo::PeerObservation {
                abi_version: 1,
                struct_size: size_of::<echo::PeerObservation>() as u32,
                state: 3,
                first_cause: 2,
                ..Default::default()
            })
            .unwrap(),
        ),
    };
    assert_eq!(terminal_snapshot(report(), 1, 0).unwrap().first_cause, 2);
    assert!(terminal_snapshot(report(), 1, 1).is_none());
    let proxy = || {
        let mut value = report();
        value.native.as_mut().unwrap()["transport"] = 1.into();
        value
    };
    assert_eq!(terminal_snapshot(proxy(), 1, 1).unwrap().transport, 1);
    assert!(terminal_snapshot(proxy(), 1, 0).is_none());

    assert!(terminal_snapshot(report(), 2, 0).is_none());
    let mut r = report();
    r.text = Some(rptadv_echo_ipc::exchange::Message {
        sender: "N0CALL".into(),
        body: "hello".into(),
        represented: 0,
        expires: 1,
    });
    assert!(terminal_snapshot(r, 1, 0).is_none());
    let mut r = report();
    r.connected = Some(id);
    assert!(terminal_snapshot(r, 1, 0).is_none());
    let mut r = report();
    r.finish = Some(Finish {
        attachment: id,
        end: 640,
        token: 1,
    });
    assert!(terminal_snapshot(r, 1, 0).is_none());
    for field in ["state", "first_cause", "struct_size"] {
        let mut r = report();
        r.native.as_mut().unwrap()[field] = 0.into();
        assert!(terminal_snapshot(r, 1, 0).is_none());
    }
}

#[tokio::test]
async fn unreachable_worker_cannot_exhaust_the_systemd_socket_trigger_limit() {
    let mut gateway = Gateway::systemd().unwrap();
    gateway.path = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let mut owner = Owner::new(gateway, Visible::default(), deny);
    for _ in 0..5 {
        assert_eq!(
            owner.reconnect().await.unwrap_err().kind(),
            ErrorKind::NotFound
        );
        owner.retire();
    }
    assert_eq!(
        owner.reconnect().await.unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    assert_eq!(
        owner
            .transition(1, 1, vec![(1, row())])
            .await
            .unwrap_err()
            .kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn refused_rejoins_leave_an_attempt_after_the_worker_watchdog() {
    let mut activations = Activations::default();
    let start = tokio::time::Instant::now();
    activations.record(start);
    let watchdog = start + Duration::from_secs(20);
    let abort = watchdog + Duration::from_secs(2);
    let mut next = start + retry_delay(true);
    assert_eq!(next - start, Duration::from_millis(500));
    // The initial worker still owns the socket. Every refusal consumes
    // a real attempt, even if the kernel returns an error immediately.
    for _ in 0..3 {
        assert!(next < watchdog);
        assert_eq!(activations.earliest(next), next);
        activations.record(next);
        next += retry_delay(false);
    }
    assert!(next > abort && next < watchdog + Duration::from_secs(12));
    assert_eq!(activations.earliest(next), next);
    activations.record(next);
    assert_eq!(activations.earliest(next), start + Duration::from_secs(61));
}

#[tokio::test]
async fn reversing_an_empty_selection_does_not_advance_the_basis_or_open_a_session() {
    let mut owner = Owner::new(Gateway::systemd().unwrap(), Visible::default(), deny);
    owner.transition(1, 1, vec![]).await.unwrap();
    owner.transition(1, 2, vec![]).await.unwrap();
    assert!(owner.published);
    assert_eq!(
        owner.transition(1, 5, vec![]).await.unwrap_err().kind(),
        ErrorKind::InvalidInput,
    );
    owner.transition(1, 3, vec![]).await.unwrap();
    owner.transition(1, 4, vec![]).await.unwrap();
    assert!(!owner.published);
    assert!(owner.next.is_none());
    assert_eq!(owner.basis, 0);
    assert!(owner.session.is_none());
}

#[tokio::test]
async fn local_playout_completion_reports_the_exact_disposition_to_the_worker() {
    use super::super::{Attachment, Endpoint, Finish, Grant, Identity};
    use crate::host_services::abi;
    use std::{ffi::c_void, ptr};

    unsafe extern "C" fn play(_: *mut c_void, _: u64, _: *const f32, n: usize, _: u32) -> usize {
        n
    }
    for played in [true, false] {
        let (gateway, listener, path) = listener().await;
        let worker = Uuid::new_v4();
        let grant = Grant {
            station: gateway.station,
            worker,
            sequence: 7,
        };
        let call = super::super::tests::outbound();
        let attachment = Attachment {
            endpoint: call.endpoint,
            sequence: grant.sequence,
        };
        let finish = Finish {
            attachment,
            token: 1,
            end: 24,
        };
        let sdk = super::super::tests::sdk();
        let server = async {
            let mut ch = accept(&listener, worker).await;
            let mut inspections = 0;
            let mut completions = 0;
            while let Ok(bytes) = ch.receive_bytes().await {
                let (request, _) = decode(&bytes).unwrap();
                let mut reply = Reply {
                    grant: request.grant,
                    status: Status::Accepted,
                    observation: None,
                };
                match request.op {
                    Operation::Inspect { attachment: id, .. } => {
                        assert!(id == attachment);
                        inspections += 1;
                        reply.status = Status::Observed;
                        reply.observation = Some(Observation {
                            endpoint: Some(id),
                            generation: call.generation,
                            state: 1,
                            registered: false,
                            fresh: false,
                            available: false,
                            connected: Some(id),
                            finish: Some(finish),
                            text: (inspections == 1).then(|| rptadv_echo_ipc::exchange::Message {
                                sender: "N0CALL".into(),
                                body: "hello".into(),
                                represented: call.remote,
                                expires: sdk.now_ns() + 1_000_000_000,
                            }),
                            native: None,
                        });
                    }
                    Operation::Renew { attachment: id, .. } => assert!(id == attachment),
                    Operation::Complete {
                        finish: received,
                        played: disposition,
                    } => {
                        assert!(received == finish);
                        assert_eq!(disposition, played);
                        completions += 1;
                    }
                    _ => panic!("unexpected operation during normal playout"),
                }
                ch.send(&reply).await.unwrap();
            }
            assert_eq!((inspections, completions), (2, 1));
        };
        let client = async {
            let mut owner = Owner::new(gateway, Visible::default(), deny);
            owner.reconnect().await.unwrap();
            let (a, b) = tokio::net::UnixStream::pair().unwrap();
            let wire = pcm_grant(call, grant);
            let offer = sdk.offer(a.as_fd(), &wire).unwrap();
            let (mut remote, mut sender) = sdk.accept_offer(b.as_fd(), &wire).unwrap();
            let (mut local, mut audio) = offer.confirm().unwrap();
            let window = local.claim_lease(&mut audio).unwrap();
            let events = local.open_events().unwrap();
            let peer = owner.attach(
                call,
                Endpoint {
                    sdk: sdk.clone(),
                    attachment,
                    grant: wire,
                    window,
                    pump: local,
                    audio,
                    events,
                    identity: Identity {
                        text: true,
                        node: call.remote,
                        generation: call.generation,
                        callsign: "N0CALL".into(),
                        source: None,
                    },
                },
            );
            let lease = owner.live[&attachment].lease.clone();
            owner.inspect(&lease, call.generation).await.unwrap();
            assert!(peer.selected(|| true));
            let sink = echo::PcmSink {
                struct_size: size_of::<echo::PcmSink>() as u32,
                abi_version: 1,
                context: ptr::null_mut(),
                audio: Some(play),
                gap: None,
            };
            let mut result: abi::rptadv_peer_source_result_v1 = unsafe { std::mem::zeroed() };
            let mut got_text = false;
            assert_eq!(
                unsafe { peer.read(0, Some(&sink), |_| got_text = true, &mut result) },
                0
            );
            assert!(got_text);
            assert_eq!(result.represented_node_number, call.remote);
            let now = sdk.now_ns();
            assert!(sender.publish(now, 0, call.expires, &[0.25; 24]));
            remote.turn(now).unwrap();
            tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    assert_eq!(unsafe { peer.read(0, Some(&sink), |_| {}, &mut result) }, 0);
                    if result.finish_pending != 0 {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(
                unsafe { peer.read(if played { 1 } else { 2 }, Some(&sink), |_| {}, &mut result) },
                0
            );
            assert!(!peer.finished());
            owner.inspect(&lease, call.generation).await.unwrap();
            assert!(peer.finished());
            owner.retire();
            assert!(!peer.current());
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(server, client);
        })
        .await
        .unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[tokio::test]
async fn native_echo_text_cannot_outlive_its_pcm_lease() {
    use super::super::{Attachment, Endpoint, Grant, Identity};
    let (gateway, listener, path) = listener().await;
    let worker = Uuid::new_v4();
    let grant = Grant {
        station: gateway.station,
        worker,
        sequence: 7,
    };
    let call = super::super::tests::outbound();
    let attachment = Attachment {
        endpoint: call.endpoint,
        sequence: grant.sequence,
    };
    let sdk = super::super::tests::sdk();
    let server = async {
        let mut ch = accept(&listener, worker).await;
        let (request, _) = decode(&ch.receive_bytes().await.unwrap()).unwrap();
        assert!(
            matches!(request.op, Operation::Inspect { attachment: id, .. } if id == attachment)
        );
        ch.send(&Reply {
            grant: request.grant,
            status: Status::Observed,
            observation: Some(Observation {
                endpoint: Some(attachment),
                generation: call.generation,
                state: 1,
                registered: false,
                fresh: false,
                available: false,
                connected: Some(attachment),
                finish: None,
                text: Some(rptadv_echo_ipc::exchange::Message {
                    sender: "N0CALL".into(),
                    body: "This must not reach the receiver".into(),
                    represented: call.remote,
                    expires: call.expires + 1,
                }),
                native: None,
            }),
        })
        .await
        .unwrap();
        // An invalid observation must not advance to a renewal.
        assert!(ch.receive_bytes().await.is_err());
    };
    let client = async {
        let mut owner = Owner::new(gateway, Visible::default(), deny);
        owner.reconnect().await.unwrap();
        let (a, b) = tokio::net::UnixStream::pair().unwrap();
        let wire = pcm_grant(call, grant);
        let offered = sdk.offer(a.as_fd(), &wire).unwrap();
        let _remote = sdk.accept_offer(b.as_fd(), &wire).unwrap();
        let (mut pump, mut audio) = offered.confirm().unwrap();
        let window = pump.claim_lease(&mut audio).unwrap();
        let events = pump.open_events().unwrap();
        assert!(window.expires() <= call.expires);
        let peer = owner.attach(
            call,
            Endpoint {
                sdk: sdk.clone(),
                attachment,
                grant: wire,
                window,
                pump,
                audio,
                events,
                identity: Identity {
                    text: true,
                    node: call.remote,
                    generation: call.generation,
                    callsign: "N0CALL".into(),
                    source: None,
                },
            },
        );
        let lease = owner.live[&attachment].lease.clone();
        assert!(peer.current());
        assert!(!peer.selected(|| true));
        assert_eq!(
            owner
                .inspect(&lease, call.generation)
                .await
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData
        );
        assert!(!peer.selected(|| true));
        drop(peer);
    };
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(server, client);
    })
    .await;
    std::fs::remove_file(path).unwrap();
    result.unwrap();
    eprintln!("ACTUAL_NATIVE_ECHO_TEXT_LEASE_EXPIRY_REJECTED");
}

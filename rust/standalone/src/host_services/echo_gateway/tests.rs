//! Authentication, activation receipts and stale replies using the actual station channel.
use super::*;
use rptadv_station_ipc::service_uid;
use tokio::net::UnixListener;

pub(super) fn sdk() -> pcm::Sdk {
    Gateway::systemd().unwrap().sdk
}

pub(super) async fn run_pump(mut pump: pcm::Pump) {
    let sdk = sdk();
    let mut interval = tokio::time::interval(Duration::from_millis(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if pump.turn(sdk.now_ns()).is_err() {
            break;
        }
    }
}

pub(super) async fn listener() -> (Gateway, UnixListener, std::path::PathBuf) {
    let mut gateway = Gateway::systemd().unwrap();
    assert_eq!((gateway.uid, gateway.pid), (0, 1));
    assert_eq!(gateway.path, std::path::Path::new(SOCKET));
    let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let listener = UnixListener::bind(&path).unwrap();
    gateway.path = path.clone();
    gateway.uid = service_uid();
    gateway.pid = std::process::id() as i32;
    (gateway, listener, path)
}

pub(super) async fn accept(listener: &UnixListener, worker: Uuid) -> Channel<LIMIT> {
    let (stream, _) = listener.accept().await.unwrap();
    let mut channel = Channel::negotiate(stream, service_uid()).await.unwrap();
    channel
        .send(&serde_json::json!({"worker":worker}))
        .await
        .unwrap();
    channel
}

#[tokio::test]
async fn receipt_identity_is_exact_and_a_refusal_allows_explicit_reverse() {
    let (gateway, listener, path) = listener().await;
    let station = gateway.station;
    let worker = Uuid::new_v4();
    let serve = async {
        let mut channel = accept(&listener, worker).await;
        for sequence in 1..=4 {
            let (request, private) =
                rptadv_echo_ipc::decode(&channel.receive_bytes().await.unwrap()).unwrap();
            assert!(private.directory.is_none() && private.proxy.is_none());
            assert!(
                request.grant
                    == Grant {
                        station,
                        worker,
                        sequence
                    }
            );
            let status = match (sequence, request.op) {
                (
                    1,
                    Operation::Begin {
                        basis: 0,
                        attempt: 1,
                    },
                ) => Status::Accepted,
                (
                    2,
                    Operation::Step {
                        attempt: 1,
                        phase: 1,
                    },
                ) => Status::Refused,
                (
                    3,
                    Operation::Step {
                        attempt: 1,
                        phase: 3,
                    },
                ) => Status::Accepted,
                (4, Operation::Withdraw) => Status::Accepted,
                _ => panic!(),
            };
            channel
                .send(&Reply {
                    grant: request.grant,
                    status,
                    observation: None,
                })
                .await
                .unwrap();
        }
    };
    let connect = async {
        let session = gateway.connect().await.unwrap();
        let (session, ack) = session
            .command(
                Operation::Begin {
                    basis: 0,
                    attempt: 1,
                },
                CredentialSpans::default(),
            )
            .await
            .unwrap();
        assert!(ack.status == Status::Accepted);
        let (session, ack) = session
            .command(
                Operation::Step {
                    attempt: 1,
                    phase: 1,
                },
                CredentialSpans::default(),
            )
            .await
            .unwrap();
        assert!(ack.status == Status::Refused);
        let (session, ack) = session
            .command(
                Operation::Step {
                    attempt: 1,
                    phase: 3,
                },
                CredentialSpans::default(),
            )
            .await
            .unwrap();
        assert!(ack.status == Status::Accepted);
        let returned = session.withdraw().await.unwrap();
        assert!(returned.station == station);
    };
    tokio::join!(serve, connect);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn reject_missing_worker_stale_receipts_invalid_observations_and_lost_channels() {
    for issue in [
        "nil",
        "stale",
        "closed",
        "wrong",
        "missing",
        "unknown",
        "generation",
        "state",
        "online",
        "unexpected",
        "negative",
        "withdraw",
    ] {
        let (gateway, listener, path) = listener().await;
        let worker = if issue == "nil" {
            Uuid::nil()
        } else {
            Uuid::new_v4()
        };
        let serve = async {
            let mut channel = accept(&listener, worker).await;
            if issue == "nil" {
                return;
            }
            let (request, _) =
                rptadv_echo_ipc::decode(&channel.receive_bytes().await.unwrap()).unwrap();
            let mut grant = request.grant;
            if issue == "closed" {
                return;
            }
            if issue == "stale" {
                grant.sequence += 1;
            }
            let status = match issue {
                "wrong" => "accepted",
                "negative" | "withdraw" => "refused",
                _ => "observed",
            };
            let generation = if issue == "generation" { 0 } else { 1 };
            let mut reply = serde_json::json!({"grant":grant,"status":status});
            if !matches!(issue, "missing" | "wrong" | "withdraw") {
                let state = if issue == "state" { 5 } else { 2 };
                reply["observation"] = serde_json::json!({"state":state,"registered":true,"fresh":true,"available":true,"generation":generation});
            }
            if issue == "unknown" {
                reply["unexpected"] = true.into();
            }
            channel.send(&reply).await.unwrap();
        };
        let connect = async {
            let session = gateway.connect().await;
            if issue == "nil" {
                assert!(session.is_err());
                return;
            }
            let session = session.unwrap();
            if issue == "withdraw" {
                assert!(session.withdraw().await.is_err());
                return;
            }
            let op = if issue == "unexpected" {
                Operation::Begin {
                    basis: 0,
                    attempt: 1,
                }
            } else {
                Operation::Observe(Binding {
                    port: Uuid::new_v4(),
                    account: Uuid::new_v4(),
                    version: Uuid::new_v4(),
                    proxy_credential_version: None,
                    label: 1,
                })
            };
            let result = session.command(op, CredentialSpans::default()).await;
            if issue == "online" {
                let (_, ack) = result.unwrap();
                assert!(ack.observation.unwrap().registered);
            } else {
                assert!(result.is_err(), "{issue}");
            }
        };
        tokio::join!(serve, connect);
        std::fs::remove_file(path).unwrap();
    }
}

#[tokio::test]
async fn station_cannot_replay_the_same_worker_after_a_confirmed_withdrawal() {
    let (gateway, listener, path) = listener().await;
    let worker = Uuid::new_v4();
    let serve = async {
        let mut channel = accept(&listener, worker).await;
        let (request, _) =
            rptadv_echo_ipc::decode(&channel.receive_bytes().await.unwrap()).unwrap();
        assert!(matches!(request.op, Operation::Withdraw));
        channel
            .send(&Reply {
                grant: request.grant,
                status: Status::Accepted,
                observation: None,
            })
            .await
            .unwrap();
        drop(channel);
        let retired = accept(&listener, worker).await;
        drop(retired);
    };
    let connect = async {
        let original = gateway.connect().await.unwrap();
        let reuse = original.withdraw().await.unwrap();
        assert!(reuse.connect().await.is_err());
    };
    tokio::join!(serve, connect);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn reject_mismatched_listener_identity_and_invalid_local_authority() {
    for test in ["uid", "pid", "hello", "withdraw", "overflow", "credential"] {
        let (mut gateway, listener, path) = listener().await;
        if test == "uid" {
            gateway.uid = gateway.uid.wrapping_add(1);
        }
        if test == "pid" {
            gateway.pid += 1;
        }
        let serve = async {
            if matches!(test, "uid" | "pid") {
                let (stream, _) = listener.accept().await.unwrap();
                assert!(
                    Channel::<LIMIT>::negotiate(stream, service_uid())
                        .await
                        .is_err()
                );
            } else if test == "hello" {
                let (stream, _) = listener.accept().await.unwrap();
                let mut channel = Channel::<LIMIT>::negotiate(stream, service_uid())
                    .await
                    .unwrap();
                channel
                    .send(&serde_json::json!({"worker":Uuid::new_v4(),"other":1}))
                    .await
                    .unwrap();
            } else {
                let mut channel = accept(&listener, Uuid::new_v4()).await;
                assert!(channel.receive_bytes().await.is_err());
            }
        };
        let connect = async {
            let result = gateway.connect().await;
            if matches!(test, "uid" | "pid" | "hello") {
                assert!(result.is_err());
                return;
            }
            let mut session = result.unwrap();
            if test == "overflow" {
                session.sequence = u64::MAX;
            }
            let op = if test == "withdraw" {
                Operation::Withdraw
            } else {
                Operation::Begin {
                    basis: 0,
                    attempt: 1,
                }
            };
            let private = [7];
            assert!(
                session
                    .command(
                        op,
                        CredentialSpans {
                            directory: (test == "credential").then_some(&private),
                            proxy: None
                        }
                    )
                    .await
                    .is_err()
            );
        };
        tokio::join!(serve, connect);
        std::fs::remove_file(path).unwrap();
    }
}

pub(super) fn outbound() -> Call {
    Call {
        key: Binding {
            port: Uuid::new_v4(),
            account: Uuid::new_v4(),
            version: Uuid::new_v4(),
            proxy_credential_version: None,
            label: 42,
        },
        generation: 4,
        endpoint: Uuid::new_v4(),
        remote: 123456,
        inbound: false,
        expires: sdk().now_ns() + 8_000_000_000,
    }
}

#[tokio::test]
async fn station_requires_exact_peer_identity_policy_and_pcm_ack() {
    for issue in [
        "grant",
        "call",
        "absent",
        "generation",
        "node",
        "callsign",
        "direction",
        "source",
        "unspecified",
        "broadcast",
        "multicast",
        "bad_name",
        "zero",
        "denied",
        "unexpected",
        "receipt",
        "observed",
        "refused",
        "accepted",
    ] {
        let (gateway, listener, path) = listener().await;
        let mut call = outbound();
        call.inbound = matches!(
            issue,
            "source" | "accepted" | "unspecified" | "broadcast" | "multicast"
        );
        let serve = async {
            let mut channel = accept(&listener, Uuid::new_v4()).await;
            let (request, secret) =
                rptadv_echo_ipc::decode(&channel.receive_bytes().await.unwrap()).unwrap();
            assert!(
                secret.directory.is_none()
                    && secret.proxy.is_none()
                    && matches!(request.op,Operation::Call(row) if row==call)
            );
            let mut grant = request.grant;
            if issue == "grant" {
                grant.sequence += 1
            }
            let mut proposal = Proposal {
                grant,
                call,
                peer: (issue != "absent").then(|| Identity {
                    text: false,
                    generation: if issue == "generation" { 0 } else { 3 },
                    node: match issue {
                        "node" => 1,
                        "zero" => 0,
                        _ => 123456,
                    },
                    callsign: if issue == "bad_name" {
                        "N0CALL\n".into()
                    } else if issue == "callsign" {
                        String::new()
                    } else {
                        "N0CALL".into()
                    },
                    source: match issue {
                        "direction" | "accepted" => Some("127.0.0.2:5199".parse().unwrap()),
                        "source" => Some("127.0.0.2:0".parse().unwrap()),
                        "unspecified" => Some("0.0.0.0:5199".parse().unwrap()),
                        "broadcast" => Some("255.255.255.255:5199".parse().unwrap()),
                        "multicast" => Some("224.0.0.1:5199".parse().unwrap()),
                        _ => None,
                    },
                }),
            };
            if issue == "call" {
                proposal.call.endpoint = Uuid::new_v4();
            }
            channel.send(&proposal).await.unwrap();
            if !matches!(
                issue,
                "denied" | "unexpected" | "receipt" | "observed" | "refused" | "accepted"
            ) {
                return;
            }
            let decision: Decision =
                serde_json::from_slice(&channel.receive_bytes().await.unwrap()).unwrap();
            assert!(decision.proposal == proposal);
            assert_eq!(decision.allow, !matches!(issue, "denied" | "unexpected"));
            let endpoint = if decision.allow {
                let socket = channel.as_ref();
                Some(
                    socket
                        .async_io(tokio::io::Interest::READABLE, || {
                            sdk().accept_offer(socket.as_fd(), &pcm_grant(call, grant))
                        })
                        .await
                        .unwrap(),
                )
            } else {
                None
            };
            if issue == "observed" {
                let observation = serde_json::json!({"generation":1,"state":2,"registered":true,"fresh":true,"available":true});
                channel.send(&serde_json::json!({"grant":grant,"status":"accepted","observation":observation})).await.unwrap();
                return;
            }
            if issue == "receipt" {
                grant.sequence += 1;
            }
            let status = if matches!(issue, "refused" | "denied") {
                Status::Refused
            } else {
                Status::Accepted
            };
            channel
                .send(&Reply {
                    grant,
                    status,
                    observation: None,
                })
                .await
                .unwrap();
            if issue == "accepted" {
                let (mut owner, mut audio) = endpoint.unwrap();
                let mut events = owner.open_events().unwrap();
                let run = tokio::spawn(run_pump(owner));
                let now = sdk().now_ns();
                assert!(audio.publish(now, 42, call.expires, &[0.25; 32]));
                assert!(
                    events
                        .send(
                            now,
                            pcm::Event {
                                kind: pcm::EventKind::RemoteKey(true),
                                token: 1,
                                expires: call.expires
                            }
                        )
                        .unwrap()
                );
                channel.receive_bytes().await.unwrap();
                run.abort();
            }
        };
        let select = async {
            let session = gateway.connect().await.unwrap();
            let result = session
                .call(call, |identity| {
                    assert!(matches!(
                        issue,
                        "denied" | "unexpected" | "receipt" | "observed" | "refused" | "accepted"
                    ));
                    assert_eq!(identity.callsign, "N0CALL");
                    !matches!(issue, "denied" | "unexpected")
                })
                .await;
            match issue {
                "absent" | "denied" | "refused" => assert!(result.unwrap().1.is_none()),
                "accepted" => {
                    let (mut session, endpoint) = result.unwrap();
                    let mut selected = endpoint.unwrap();
                    assert_eq!(selected.identity.generation, 3);
                    assert_eq!(selected.attachment.endpoint, call.endpoint);
                    assert_eq!(selected.attachment.sequence, 1);
                    let run = tokio::spawn(run_pump(selected.pump));
                    timeout(Duration::from_secs(1), async {
                        let mut audio = false;
                        let mut key = false;
                        while !audio || !key {
                            if let Some(block) = selected.audio.receive(sdk().now_ns()).unwrap() {
                                assert_eq!(block.position(), 42);
                                assert_eq!(block.samples(), [0.25; 32]);
                                audio = true;
                            }
                            if let Some(event) = selected.events.receive(sdk().now_ns()).unwrap() {
                                assert_eq!(event.kind, pcm::EventKind::RemoteKey(true));
                                key = true;
                            }
                            tokio::task::yield_now().await;
                        }
                    })
                    .await
                    .unwrap();
                    session
                        .channel
                        .send(&serde_json::json!(true))
                        .await
                        .unwrap();
                    run.abort();
                }
                _ => assert!(result.is_err()),
            }
        };
        tokio::join!(serve, select);
        std::fs::remove_file(path).unwrap();
    }
}

#[tokio::test]
async fn no_call_bypasses_admission_or_accepts_an_invalid_grant() {
    for issue in ["raw", "nil", "stale", "zero", "inactive"] {
        let (gateway, listener, path) = listener().await;
        let serve = async {
            let mut channel = accept(&listener, Uuid::new_v4()).await;
            assert!(channel.receive_bytes().await.is_err());
        };
        let reject = async {
            let session = gateway.connect().await.unwrap();
            let mut call = outbound();
            match issue {
                "raw" => {
                    assert!(
                        session
                            .command(Operation::Call(call), CredentialSpans::default())
                            .await
                            .is_err()
                    );
                    return;
                }
                "nil" => call.endpoint = Uuid::nil(),
                "stale" => call.expires = sdk().now_ns(),
                "zero" => call.remote = 0,
                _ => call.generation = 0,
            }
            assert!(session.call(call, |_| true).await.is_err());
        };
        tokio::join!(serve, reject);
        std::fs::remove_file(path).unwrap();
    }
}

use super::*;
use std::num::{NonZeroU16, NonZeroU64};

pub(super) fn sdk() -> Sdk {
    crate::gateway_pcm_test_sdk()
}

fn call<'a>(sdk: &Sdk, codecs: &'a [String]) -> Dial<'a> {
    Dial {
        station: Uuid::from_bytes([3; 16]),
        authority: Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::new(7).unwrap(),
            wire: NonZeroU64::new(716701).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
        },
        destination: "716799",
        address: "127.0.0.1:54231".parse().unwrap(),
        expires: sdk.now_ns() + 2_000_000_000,
        jitter_ms: [20, 40, 100],
        codecs,
    }
}

pub(super) async fn prepare(
    stream: UnixStream,
    uid: u32,
    expires: Option<u64>,
) -> (Pipe, Value, Uuid, Uuid) {
    prepare_for(
        stream,
        uid,
        expires,
        Uuid::from_bytes([3; 16]),
        Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::new(7).unwrap(),
            wire: NonZeroU64::new(716701).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
        },
    )
    .await
}

/// Perform the real local dial-worker handshake for the supplied station and authority.
pub(crate) async fn prepare_for(
    stream: UnixStream,
    uid: u32,
    expires: Option<u64>,
    station: Uuid,
    authority: Authority,
) -> (Pipe, Value, Uuid, Uuid) {
    let mut pipe = Pipe::negotiate(stream, uid).await.unwrap();
    let worker = Uuid::from_bytes([4; 16]);
    pipe.send(&json!({"worker":worker,"role":"dial"}))
        .await
        .unwrap();
    let prepare = pipe.receive().await.unwrap();
    let grant = prepare["grant"].clone();
    assert_eq!(grant["station"], json!(station));
    assert_eq!(grant["worker"], json!(worker));
    assert_eq!(grant["port_id"], json!(Uuid::from_bytes(authority.station)));
    assert_eq!(
        grant["account_id"],
        json!(Uuid::from_bytes(authority.account))
    );
    assert_eq!(grant["generation"], authority.generation.get());
    assert_eq!(
        prepare,
        json!({"op":"prepare_dial","grant":grant,
        "account":{"node":authority.wire.get(),"port":authority.port.get(),"codecs":["ulaw"]}})
    );
    pipe.send(&json!({"state":"prepared","grant":grant}))
        .await
        .unwrap();
    assert_eq!(
        pipe.receive().await.unwrap(),
        json!({"op":"activate","grant":grant})
    );
    pipe.send(&json!({"state":"active","grant":grant,"registration":"off"}))
        .await
        .unwrap();
    let request = pipe.receive().await.unwrap();
    let expires = expires.unwrap_or_else(|| request["op"]["dial"]["expires"].as_u64().unwrap());
    let endpoint: Uuid = serde_json::from_value(request["op"]["dial"]["endpoint"].clone()).unwrap();
    assert_eq!(
        request,
        json!({"grant":grant,"op":{"dial":{"endpoint":endpoint,"sequence":1,
            "destination":"716799","address":"127.0.0.1:54231","expires":expires,
            "jitter_ms":[20,40,100],"lease":"supervised","events":"asl-v2","text":"asl-radio-ingress-v1"
        }}})
    );
    (pipe, grant, worker, endpoint)
}

#[tokio::test]
async fn consumes_matched_dial_receipts_and_releases_on_explicit_withdrawal() {
    let sdk = sdk();
    let (station, remote) = UnixStream::pair().unwrap();
    let contact = station.peer_cred().unwrap();
    let codecs = ["ulaw".to_owned()];
    let call = call(&sdk, &codecs);
    let expires = call.expires;
    let other = sdk.clone();
    let server = tokio::spawn(async move {
        let (mut pipe, grant, worker, endpoint) =
            prepare(remote, contact.uid(), Some(expires)).await;
        let origin = other.now_ns().saturating_sub(20);
        let mut answer = json!({"grant":grant,"endpoint":endpoint,"sequence":1,"state":"answered",
            "codec":"ulaw","rate":8000,"events":"asl-v2","text":"asl-radio-ingress-v1","origin_ns":origin,"lease":"supervised"});
        pipe.send(&answer).await.unwrap();
        let attachment = PcmGrant {
            station: [3; 16],
            worker: *worker.as_bytes(),
            endpoint: *endpoint.as_bytes(),
            generation: 1,
            downlink: 0,
            uplink: 0,
            expires: u64::MAX,
            rate: 8000,
        };
        let (mut peer, mut audio) = timeout(EXCHANGE, async {
            loop {
                match other.accept_offer(pipe.as_ref().as_fd(), &attachment) {
                    Err(e) if e.kind() == ErrorKind::WouldBlock => tokio::task::yield_now().await,
                    result => break result.unwrap(),
                }
            }
        })
        .await
        .unwrap();
        let text_child = loop {
            pipe.as_ref().readable().await.unwrap();
            match Pipe::accept_child_stream(pipe.as_ref(), b'T') {
                Err(e) if e.kind() == ErrorKind::WouldBlock => tokio::task::yield_now().await,
                result => break result.unwrap(),
            }
        };
        assert!(
            timeout(Duration::from_millis(5), text_child.as_ref().readable())
                .await
                .is_err()
        );
        let _events = peer.open_events().unwrap();
        let mut scheduled = peer.open_scheduled_receive().unwrap();
        answer["state"] = json!("attached");
        pipe.send(&answer).await.unwrap();
        assert_eq!(
            pipe.receive().await.unwrap(),
            json!({"op":"observe","grant":grant})
        );
        let tick = other.now_ns();
        assert!(audio.publish(tick, 0, tick + 500_000_000, &[-0.25]));
        peer.turn(tick).unwrap();
        let (token, delivered) = scheduled.receive(tick).unwrap().unwrap();
        assert_eq!(
            (token.get(), delivered.position, delivered.samples),
            (1, 0, &[0.5][..])
        );
        pipe.send(&json!({"state":"active","grant":grant,"registration":"off"}))
            .await
            .unwrap();
        assert_eq!(
            pipe.receive().await.unwrap(),
            json!({"op":"withdraw","grant":grant})
        );
        pipe.send(&json!({"state":"withdrawn","grant":grant}))
            .await
            .unwrap();
    });
    let (mut owner, mut media) = timeout(
        SETUP,
        on_stream(
            &sdk,
            station,
            contact.uid(),
            contact.pid().unwrap(),
            call,
            || true,
        ),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_eq!((media.codec.as_str(), media.rate), ("ulaw", 8000));
    let tick = sdk.now_ns();
    assert!(media.audio.active(tick));
    assert!(
        media
            .scheduled
            .submit(
                tick,
                gateway_pcm::Span {
                    position: 0,
                    expires: tick + 500_000_000,
                    timestamp_ms: 0,
                    reset: true,
                    samples: &[0.5]
                }
            )
            .unwrap()
            .is_some()
    );
    owner.turn(tick).unwrap();
    let mut owner = owner.observe().await.unwrap();
    owner.turn(sdk.now_ns()).unwrap();
    let received = media.audio.receive(sdk.now_ns()).unwrap().unwrap();
    assert_eq!((received.position(), received.samples()), (0, &[-0.25][..]));
    owner.withdraw().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn refused_preparation_or_activation_never_opens_a_dial() {
    for at_activation in [false, true] {
        let sdk = sdk();
        let (station, remote) = UnixStream::pair().unwrap();
        let contact = station.peer_cred().unwrap();
        let codecs = ["ulaw".to_owned()];
        let call = call(&sdk, &codecs);
        let server = tokio::spawn(async move {
            let mut pipe = Pipe::negotiate(remote, contact.uid()).await.unwrap();
            pipe.send(&json!({"worker":Uuid::from_bytes([4; 16]),"role":"dial"}))
                .await
                .unwrap();
            let request = pipe.receive().await.unwrap();
            let grant = request["grant"].clone();
            assert_eq!(request["op"], "prepare_dial");
            if at_activation {
                pipe.send(&json!({"grant":grant,"state":"prepared"}))
                    .await
                    .unwrap();
                assert_eq!(
                    pipe.receive().await.unwrap(),
                    json!({"grant":grant,"op":"activate"})
                );
            }
            pipe.send(&json!({"grant":grant,"state":"refused"}))
                .await
                .unwrap();
            assert!(pipe.receive_frame().await.unwrap().is_none());
        });
        let result = timeout(
            SETUP,
            on_stream(
                &sdk,
                station,
                contact.uid(),
                contact.pid().unwrap(),
                call,
                || true,
            ),
        )
        .await
        .unwrap();
        assert!(matches!(result, Err(error) if error.kind() == ErrorKind::InvalidData));
        timeout(SETUP, server).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn refusal_is_distinct_but_wrong_or_stale_worker_answer_never_offers_pcm() {
    for kind in ["refused", "wrong-codec", "stale"] {
        let sdk = sdk();
        let (station, remote) = UnixStream::pair().unwrap();
        let contact = station.peer_cred().unwrap();
        let codecs = ["ulaw".to_owned()];
        let call = call(&sdk, &codecs);
        let expires = call.expires;
        let other = sdk.clone();
        let server = tokio::spawn(async move {
            let (mut pipe, grant, _, endpoint) =
                prepare(remote, contact.uid(), Some(expires)).await;
            if kind == "refused" {
                pipe.send(
                    &json!({"grant":grant,"endpoint":endpoint,"sequence":1,"state":"refused"}),
                )
                .await
                .unwrap();
                assert_eq!(
                    pipe.receive().await.unwrap(),
                    json!({"op":"withdraw","grant":grant})
                );
                pipe.send(&json!({"state":"withdrawn","grant":grant}))
                    .await
                    .unwrap();
            } else {
                let codec = if kind == "wrong-codec" {
                    "opus"
                } else {
                    "ulaw"
                };
                pipe.send(&json!({"grant":grant,"endpoint":endpoint,"sequence":1,"state":"answered",
                    "codec":codec,"rate":8000,"events":"asl-v2","text":"asl-radio-ingress-v1","origin_ns":other.now_ns(),"lease":"supervised"})).await.unwrap();
                assert_eq!(
                    pipe.receive().await.unwrap_err().kind(),
                    ErrorKind::UnexpectedEof
                );
            }
        });
        let mut seen = 0;
        let result = timeout(
            SETUP,
            on_stream(
                &sdk,
                station,
                contact.uid(),
                contact.pid().unwrap(),
                call,
                || {
                    seen += 1;
                    kind != "stale" || seen <= 2
                },
            ),
        )
        .await
        .unwrap();
        match kind {
            "refused" => assert!(result.unwrap().is_none()),
            "wrong-codec" => assert!(matches!(result,Err(e) if e.kind()==ErrorKind::InvalidData)),
            _ => assert!(matches!(result,Err(e) if e.kind()==ErrorKind::PermissionDenied)),
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn an_observation_wait_never_stalls_pcm_and_does_not_replay_on_stop() {
    let sdk = sdk();
    let (station, peer) = UnixStream::pair().unwrap();
    let contact = station.peer_cred().unwrap();
    let (local, remote) = tokio::join!(
        Pipe::connect(station, contact.uid(), contact.pid()),
        Pipe::negotiate(peer, contact.uid())
    );
    let local = local.unwrap();
    let mut remote = remote.unwrap();
    let grant = json!({"fixture":"scoped"});
    let now = sdk.now_ns();
    let attachment = PcmGrant {
        station: [1; 16],
        worker: [2; 16],
        endpoint: [3; 16],
        generation: 1,
        downlink: 0,
        uplink: 0,
        expires: now + 2_000_000_000,
        rate: 8000,
    };
    let pending = sdk.offer(local.as_ref().as_fd(), &attachment).unwrap();
    let (mut remote_pump, mut remote_media) = sdk
        .accept_offer(remote.as_ref().as_fd(), &attachment)
        .unwrap();
    let (pump, mut media) = pending.confirm().unwrap();
    let owner = Owner {
        channel: local,
        grant: grant.clone(),
        pump,
        endpoint: Uuid::from_bytes(attachment.endpoint),
        sequence: attachment.generation,
        playout: None,
        text: None,
    };

    let (shutdown, stop) = tokio::sync::oneshot::channel();
    let (observed, started) = tokio::sync::oneshot::channel();
    let (received, delivered) = tokio::sync::oneshot::channel();
    let (release, finish_observe) = tokio::sync::oneshot::channel();
    let clock = sdk.clone();
    let server = tokio::spawn(async move {
        assert_eq!(
            remote.receive().await.unwrap(),
            json!({"grant":grant,"op":"observe"})
        );
        observed.send(()).unwrap();
        timeout(EXCHANGE, async {
            loop {
                let now = clock.now_ns();
                remote_pump.turn(now).unwrap();
                if let Some(block) = remote_media.receive(now).unwrap() {
                    assert_eq!(block.samples(), &[0.5]);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        received.send(()).unwrap();
        finish_observe.await.unwrap();
        remote
            .send(&json!({"grant":grant,"state":"active","registration":"off"}))
            .await
            .unwrap();
        assert_eq!(
            remote.receive().await.unwrap(),
            json!({"grant":grant,"op":"withdraw"})
        );
        remote
            .send(&json!({"grant":grant,"state":"withdrawn"}))
            .await
            .unwrap();
    });
    let clock = sdk.clone();
    let task = tokio::spawn(async move {
        owner
            .supervise_at(
                &clock,
                async {
                    let _ = stop.await;
                },
                Duration::from_millis(1),
            )
            .await
    });
    started.await.unwrap();
    let tick = sdk.now_ns();
    assert!(media.publish(tick, 0, tick + 1_000_000_000, &[0.5]));
    delivered.await.unwrap();
    shutdown.send(()).unwrap();
    release.send(()).unwrap();
    task.await.unwrap().unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn live_playout_requires_exact_ordered_receipts_and_retires_on_unknown_outcome() {
    for (ack, expected) in [
        ("applied", Some(true)),
        ("refused", Some(false)),
        ("wrong-id", None),
    ] {
        let sdk = sdk();
        let (station, peer) = UnixStream::pair().unwrap();
        let contact = station.peer_cred().unwrap();
        let (local, remote) = tokio::join!(
            Pipe::connect(station, contact.uid(), contact.pid()),
            Pipe::negotiate(peer, contact.uid())
        );
        let local = local.unwrap();
        let mut remote = remote.unwrap();
        let grant = json!({"fixture":"scoped"});
        let endpoint = Uuid::from_bytes([3; 16]);
        let now = sdk.now_ns();
        let attachment = PcmGrant {
            station: [1; 16],
            worker: [2; 16],
            endpoint: *endpoint.as_bytes(),
            generation: 2,
            downlink: 0,
            uplink: 0,
            expires: now + 3_000_000_000,
            rate: 8000,
        };
        let pending = sdk.offer(local.as_ref().as_fd(), &attachment).unwrap();
        let (_remote, _audio) = sdk
            .accept_offer(remote.as_ref().as_fd(), &attachment)
            .unwrap();
        let (pump, _media) = pending.confirm().unwrap();
        let mut owner = Owner {
            channel: local,
            grant: grant.clone(),
            pump,
            endpoint,
            sequence: 2,
            playout: None,
            text: None,
        };
        let mut management = owner.connect_playout().unwrap();
        assert!(
            matches!(owner.connect_playout(), Err(error) if error.kind()==ErrorKind::AlreadyExists)
        );
        let delays = super::super::playout::Delays::new(20, 40, 80).unwrap();
        let receipt = management.request(delays).unwrap();
        let (stop, cancelled) = tokio::sync::oneshot::channel();
        let clock = sdk.clone();
        let task = tokio::spawn(async move {
            owner
                .supervise(&clock, async {
                    let _ = cancelled.await;
                })
                .await
        });
        let change = json!({"endpoint":endpoint,"sequence":2,"id":1,"jitter_ms":[20,40,80]});
        assert_eq!(
            remote.receive().await.unwrap(),
            json!({"grant":grant,"op":{"playout":change}})
        );
        let mut response = json!({"grant":grant,"state":ack,"playout":change});
        if ack == "wrong-id" {
            response["state"] = json!("applied");
            response["playout"]["id"] = json!(99);
        }
        remote.send(&response).await.unwrap();
        if let Some(expected) = expected {
            timeout(EXCHANGE, async {
                loop {
                    if let Some(observed) = receipt.applied() {
                        assert_eq!(observed, expected);
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            stop.send(()).unwrap();
            assert_eq!(
                remote.receive().await.unwrap(),
                json!({"grant":grant,"op":"withdraw"})
            );
            remote
                .send(&json!({"grant":grant,"state":"withdrawn"}))
                .await
                .unwrap();
            task.await.unwrap().unwrap();
        } else {
            assert!(matches!(task.await.unwrap(),Err(e) if e.kind()==ErrorKind::InvalidData));
            assert_eq!(receipt.applied(), Some(false));
        }
        assert!(management.request(delays).is_none());
    }
}

/// Keep the authenticated parent and the two independent media ends in the fixture.
async fn supervised_leg(sdk: &Sdk) -> (Owner, Pipe, Audio, Pump, Audio) {
    let (station, peer) = UnixStream::pair().unwrap();
    let contact = station.peer_cred().unwrap();
    let (local, remote) = tokio::join!(
        Pipe::connect(station, contact.uid(), contact.pid()),
        Pipe::negotiate(peer, contact.uid())
    );
    let local = local.unwrap();
    let remote = remote.unwrap();
    let attachment = PcmGrant {
        station: [1; 16],
        worker: [2; 16],
        endpoint: [3; 16],
        generation: 1,
        downlink: 0,
        uplink: 0,
        expires: u64::MAX,
        rate: 8000,
    };
    let pending = sdk.offer(local.as_ref().as_fd(), &attachment).unwrap();
    let (peer, audio) = sdk
        .accept_offer(remote.as_ref().as_fd(), &attachment)
        .unwrap();
    let (pump, media) = pending.confirm().unwrap();
    let owner = Owner {
        channel: local,
        grant: json!({"fixture":"scoped"}),
        pump,
        endpoint: Uuid::from_bytes(attachment.endpoint),
        sequence: 1,
        playout: None,
        text: None,
    };
    assert!(media.active(sdk.now_ns()));
    (owner, remote, media, peer, audio)
}

/// The peer still owes a control receipt. A second frame or EOF is premature.
async fn retired_before_receipt(sdk: &Sdk, media: &Audio, remote: &Pipe) {
    use std::io::Read;
    while media.active(sdk.now_ns()) {
        tokio::task::yield_now().await;
    }
    // Inspect the nonblocking socket directly, independently of Tokio readiness.
    let fd = remote.as_ref().as_fd().try_clone_to_owned().unwrap();
    let mut socket = std::os::unix::net::UnixStream::from(fd);
    assert_eq!(
        socket.read(&mut [0]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

/// The sole withdrawal belongs to this grant and must finish before the owner exits.
async fn confirm_retirement(
    remote: &mut Pipe,
    grant: &Value,
    task: tokio::task::JoinHandle<io::Result<()>>,
) -> io::Result<()> {
    assert_eq!(
        remote.receive().await.unwrap(),
        json!({"grant":grant,"op":"withdraw"})
    );
    assert!(!task.is_finished());
    remote
        .send(&json!({"grant":grant,"state":"withdrawn"}))
        .await
        .unwrap();
    let result = task.await.unwrap();
    assert!(remote.receive_frame().await.unwrap().is_none());
    result
}

#[tokio::test]
async fn remote_pcm_close_finishes_observe_then_withdraws_once() {
    timeout(SETUP, async {
        let sdk = sdk();
        let (owner, mut remote, media, peer, _audio) = supervised_leg(&sdk).await;
        let grant = owner.grant.clone();
        let clock = sdk.clone();
        let task = tokio::spawn(async move {
            owner
                .supervise_at(&clock, std::future::pending(), Duration::from_millis(1))
                .await
        });
        assert_eq!(
            remote.receive().await.unwrap(),
            json!({"grant":grant,"op":"observe"})
        );
        drop(peer);
        retired_before_receipt(&sdk, &media, &remote).await;
        remote
            .send(&json!({"grant":grant,"state":"active","registration":"off"}))
            .await
            .unwrap();
        let error = confirm_retirement(&mut remote, &grant, task)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ConnectionAborted);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn remote_text_close_finishes_playout_then_withdraws_once() {
    timeout(SETUP, async {
        let sdk = sdk();
        let (mut owner, mut remote, media, _peer, _audio) = supervised_leg(&sdk).await;
        let channel = gateway_text::offer(owner.channel.as_ref()).unwrap();
        let mut child = Pipe::accept_child_stream(remote.as_ref(), b'T').unwrap();
        let (text, _product) = gateway_text::Transport::attached_radio(channel);
        owner.text = Some(text);
        let grant = owner.grant.clone();
        let endpoint = owner.endpoint;
        let mut management = owner.connect_playout().unwrap();
        let delays = super::super::playout::Delays::new(20, 40, 80).unwrap();
        let receipt = management.request(delays).unwrap();
        let clock = sdk.clone();
        let task =
            tokio::spawn(async move { owner.supervise(&clock, std::future::pending()).await });
        let change = json!({"endpoint":endpoint,"sequence":1,"id":1,"jitter_ms":[20,40,80]});
        assert_eq!(
            remote.receive().await.unwrap(),
            json!({"grant":grant,"op":{"playout":change}})
        );
        let query = json!({"endpoint":endpoint,"sequence":1,"receive":true});
        assert_eq!(
            child.receive().await.unwrap(),
            json!({"grant":grant,"op":{"text":query}})
        );
        drop(child);
        retired_before_receipt(&sdk, &media, &remote).await;
        assert_eq!(receipt.applied(), None);
        remote
            .send(&json!({"grant":grant,"state":"applied","playout":change}))
            .await
            .unwrap();
        let error = confirm_retirement(&mut remote, &grant, task)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
        assert_eq!(receipt.applied(), Some(true));
        assert!(management.request(delays).is_none());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn explicit_shutdown_retires_text_while_parent_waits_for_receipt() {
    timeout(SETUP, async {
        let sdk = sdk();
        let (mut owner, mut remote, media, _peer, _audio) = supervised_leg(&sdk).await;
        let channel = gateway_text::offer(owner.channel.as_ref()).unwrap();
        let mut child = Pipe::accept_child_stream(remote.as_ref(), b'T').unwrap();
        let (text, _product) = gateway_text::Transport::attached_radio(channel);
        owner.text = Some(text);
        let grant = owner.grant.clone();
        let clock = sdk.clone();
        let task =
            tokio::spawn(async move { owner.supervise(&clock, std::future::ready(())).await });
        assert_eq!(
            remote.receive().await.unwrap(),
            json!({"grant":grant,"op":"withdraw"})
        );
        assert!(child.receive_frame().await.unwrap().is_none());
        assert!(!task.is_finished());
        remote
            .send(&json!({"grant":grant,"state":"withdrawn"}))
            .await
            .unwrap();
        task.await.unwrap().unwrap();
        assert!(remote.receive_frame().await.unwrap().is_none());
        assert!(!media.active(sdk.now_ns()));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn explicit_shutdown_wins_over_already_closed_pcm_and_withdraws_once() {
    timeout(SETUP, async {
        let sdk = sdk();
        let (owner, mut remote, media, peer, _audio) = supervised_leg(&sdk).await;
        let grant = owner.grant.clone();
        drop(peer);
        let clock = sdk.clone();
        let task =
            tokio::spawn(async move { owner.supervise(&clock, std::future::ready(())).await });
        confirm_retirement(&mut remote, &grant, task).await.unwrap();
        assert!(!media.active(sdk.now_ns()));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn invalid_or_expired_dials_close_before_the_worker_exchange() {
    let sdk = sdk();
    assert!(matches!(
        Outbound::new(sdk.clone(), Uuid::nil()),
        Err(e) if e.kind() == ErrorKind::InvalidInput
    ));
    let codecs = ["ulaw".to_owned()];
    for case in [
        "station", "port", "account", "empty", "label", "codecs", "expired", "retired",
    ] {
        let mut request = call(&sdk, &codecs);
        match case {
            "station" => request.station = Uuid::nil(),
            "port" => request.authority.station = [0; 16],
            "account" => request.authority.account = [0; 16],
            "empty" => request.destination = "",
            "label" => request.destination = "node",
            "codecs" => request.codecs = &[],
            "expired" => request.expires = sdk.now_ns(),
            _ => {}
        }
        let (station, remote) = UnixStream::pair().unwrap();
        let credentials = station.peer_cred().unwrap();
        let result = timeout(
            EXCHANGE,
            on_stream(
                &sdk,
                station,
                credentials.uid(),
                credentials.pid().unwrap(),
                request,
                || case != "retired",
            ),
        )
        .await
        .unwrap();
        let expected = if matches!(case, "expired" | "retired") {
            ErrorKind::PermissionDenied
        } else {
            ErrorKind::InvalidInput
        };
        assert!(matches!(result, Err(e) if e.kind() == expected), "{case}");
        timeout(EXCHANGE, remote.readable()).await.unwrap().unwrap();
        assert_eq!(remote.try_read(&mut [0; 1]).unwrap(), 0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_outbound_media_offer_emfile_retires_the_dial() {
    const CHILD: &str = "RPTADV_TEST_OUTBOUND_MEDIA_FD_CHILD";
    const NAME: &str =
        "iax::gateway_outbound::tests::native_outbound_media_offer_emfile_retires_the_dial";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", "ulimit -n 64; exec \"$@\"", "sh"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        let stdout = String::from_utf8(child.stdout).unwrap();
        assert!(stdout.contains("ACTUAL_OUTBOUND_MEDIA_OFFER_EMFILE_PASS"));
        assert!(stdout.contains("test result: ok. 1 passed; 0 failed"));
        print!("{stdout}");
        return;
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let sdk = sdk();
        let (station, remote) = UnixStream::pair().unwrap();
        let contact = station.peer_cred().unwrap();
        let codecs = ["ulaw".to_owned()];
        let call = call(&sdk, &codecs);
        let expires = call.expires;
        let other = sdk.clone();
        let server = tokio::spawn(async move {
            let (mut pipe, grant, _, endpoint) =
                prepare(remote, contact.uid(), Some(expires)).await;
            let mut held = Vec::new();
            loop {
                match std::fs::File::open("/dev/null") {
                    Ok(file) => {
                        held.push(file);
                        assert!(held.len() < 64);
                    }
                    Err(error) => {
                        assert_eq!(error.raw_os_error(), Some(24));
                        break;
                    }
                }
            }
            // All existing control descriptors still work. Only establishing
            // the new native media attachment must fail in this child.
            pipe.send(
                &json!({"grant":grant,"endpoint":endpoint,"sequence":1,"state":"answered",
                "codec":"ulaw","rate":8000,"events":"asl-v2","text":"asl-radio-ingress-v1",
                "origin_ns":other.now_ns(),"lease":"supervised"}),
            )
            .await
            .unwrap();
            assert!(matches!(pipe.receive_frame().await, Ok(None)));
            drop(held);
        });
        let result = timeout(
            SETUP,
            on_stream(
                &sdk,
                station,
                contact.uid(),
                contact.pid().unwrap(),
                call,
                || true,
            ),
        )
        .await
        .unwrap();
        assert!(result.is_err());
        timeout(SETUP, server).await.unwrap().unwrap();
    });
    println!("ACTUAL_OUTBOUND_MEDIA_OFFER_EMFILE_PASS");
}

//! Exercise the synchronous halves of TLS admission with actual client certificate proofs.
use super::*;

#[path = "../../tests/support/https_pki.rs"]
mod pki;

struct Queue {
    state: Shared,
    server: Arc<SingleCertAndKey>,
    ca: CertificateDer<'static>,
    chain: Chain,
    actor: ServiceId,
}

impl Queue {
    fn new() -> Self {
        let pki = pki::Pki::new();
        let queue = Self {
            state: Arc::new(Mutex::new(State {
                snapshot: None,
                pending: VecDeque::new(),
                last_id: 0,
                refresh: Arc::new(Notify::new()),
            })),
            server: ServerIdentity::new(vec![pki.cert("server")], pki.key("server"))
                .into_resolver()
                .unwrap(),
            ca: pki.cert("client"),
            chain: Arc::from([pki.cert("cli")]),
            actor: ServiceId::new("client").unwrap(),
        };
        queue.replace_trust();
        queue
    }

    fn replace_trust(&self) {
        let trust = ServiceTrust::new(
            vec![self.ca.clone()],
            vec![(ServiceTrust::leaf_pin(&self.chain[0]), self.actor.clone())],
        )
        .unwrap();
        let next = Snapshot::new(&self.server, trust).unwrap();
        self.state.lock().unwrap().snapshot = Some(next);
    }

    fn proof(&self) -> ClaimProof {
        let trust = self.state.lock().unwrap().trust().unwrap();
        ClaimProof::verify(trust, &self.chain, &self.actor, false).unwrap()
    }

    fn offer(
        &self,
        proof: ClaimProof,
        deadline: Instant,
    ) -> Option<(oneshot::Receiver<CoordinatorReply>, Waiting)> {
        enqueue(
            &self.state,
            self.chain.clone(),
            (self.actor.clone(), ConnectionProof(Arc::new(true.into()))),
            HttpInput {
                method: Method::GET,
                target: "/".parse().unwrap(),
                headers: HeaderMap::new(),
                body: RequestBody(Zeroizing::new(Vec::new())),
                browser_principal: None,
                api_credential: None,
                status_upgrade: false,
                projection: false,
            },
            proof,
            deadline,
        )
    }
}

#[test]
fn coordinator_skips_withdrawn_and_expired_requests_before_claiming_the_last_id() {
    let queue = Queue::new();
    let mut inbox = CoordinatorInbox(queue.state.clone());
    let stale = queue.proof();
    queue.replace_trust();
    let live = || Instant::now() + ADMISSION;
    assert!(queue.offer(stale, live()).is_none());
    queue.state.lock().unwrap().last_id = u64::MAX - 3;
    let (reply, _withdrawn) = queue.offer(queue.proof(), live()).unwrap();
    drop(reply);
    let (mut expired_reply, _expired) = queue.offer(queue.proof(), Instant::now()).unwrap();
    let (mut last_reply, last) = queue.offer(queue.proof(), live()).unwrap();
    assert!(queue.offer(queue.proof(), live()).is_none());
    let request = inbox.try_recv().unwrap();
    assert_eq!(request.id, DeliveryId(u64::MAX));
    assert_eq!(request.id, last.id);
    assert_eq!(request.actor, queue.actor);
    request.respond(http::empty(StatusCode::OK));
    for (reply, expected) in [
        (&mut expired_reply, StatusCode::SERVICE_UNAVAILABLE),
        (&mut last_reply, StatusCode::OK),
    ] {
        let Ok(CoordinatorReply::Http(response)) = reply.try_recv() else {
            panic!("expected HTTP reply")
        };
        assert_eq!(response.status(), expected);
    }
    assert!(inbox.try_recv().is_none());
}

#[test]
fn refreshing_a_pending_proof_honors_withdrawal_and_a_newer_trust_generation() {
    let queue = Queue::new();
    let mut inbox = CoordinatorInbox(queue.state.clone());
    let (mut cancelled_reply, withdrawn) = queue
        .offer(queue.proof(), Instant::now() + ADMISSION)
        .unwrap();
    queue.replace_trust();
    refresh_pending_with(&queue.state, |trust, chain, actor, proxy| {
        assert!(withdrawn.cancel());
        ClaimProof::verify(trust, chain, actor, proxy)
    });
    assert!(matches!(
        cancelled_reply.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
    let (_reply, waiting) = queue
        .offer(queue.proof(), Instant::now() + ADMISSION)
        .unwrap();
    queue.replace_trust();
    refresh_pending_with(&queue.state, |trust, chain, actor, proxy| {
        let proof = ClaimProof::verify(trust, chain, actor, proxy);
        queue.replace_trust();
        proof
    });
    assert!(inbox.try_recv().is_none());
    refresh_pending(&queue.state);
    assert_eq!(inbox.try_recv().unwrap().id, waiting.id);
    drop(inbox);
    refresh_pending(&queue.state);
    assert!(queue.state.lock().unwrap().trust().is_none());
}

#[test]
fn coordinator_claims_an_intact_request_after_a_queue_owner_panics() {
    let queue = Queue::new();
    let mut inbox = CoordinatorInbox(queue.state.clone());
    let (mut reply, waiting) = queue
        .offer(queue.proof(), Instant::now() + ADMISSION)
        .unwrap();
    let state = queue.state.clone();
    let failed = thread::spawn(move || {
        let _guard = state.lock().unwrap();
        panic!("isolated queue owner stopped while holding its guard");
    })
    .join();
    let poisoned = queue.state.is_poisoned();
    let claim = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inbox.try_recv()));
    // The fault left the queue intact; normal teardown also needs a healthy mutex.
    queue.state.clear_poison();
    assert!(failed.is_err() && poisoned);
    let request = claim.unwrap().unwrap();
    assert_eq!(request.id, waiting.id);
    request.respond(http::empty(StatusCode::NO_CONTENT));
    let Ok(CoordinatorReply::Http(response)) = reply.try_recv() else {
        panic!("expected a reply to the recovered request");
    };
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(inbox.try_recv().is_none());
}

#[tokio::test]
async fn handshaking_tls_record_cannot_start_http_or_queue_a_request() {
    let queue = Queue::new();
    let mut inbox = CoordinatorInbox(queue.state.clone());
    let config = queue
        .state
        .lock()
        .unwrap()
        .snapshot
        .as_ref()
        .unwrap()
        .config
        .clone();
    let server = rustls::ServerConnection::new(config.unwrap()).unwrap();
    assert!(server.is_handshaking());
    let peer = server.peer_certificates().map(Arc::from);
    http::Connection::while_authenticated(
        peer,
        queue.state.clone(),
        Arc::new(OriginPolicy::new(vec!["localhost".into()], vec![]).unwrap()),
        async |_| panic!("HTTP task started without an authenticated peer"),
    )
    .await;
    assert!(inbox.try_recv().is_none());
}

#[tokio::test]
async fn one_authenticated_station_channel_preserves_claims_and_retires_the_connection() {
    use rptadv_station_ipc::service_uid;
    use tokio::net::UnixStream;

    let queue = Queue::new();
    let trust = queue.state.lock().unwrap().trust().unwrap();
    let (service, mut inbox) = StationIngress::new(trust);
    let (api, station) = UnixStream::pair().unwrap();
    let server = tokio::spawn(async move { service.accept(station, service_uid()).await });
    let mut api = http::relay::Peer::connect(api, service_uid(), &queue.chain)
        .await
        .unwrap();
    let mut lease = None;
    for _ in 0..2 {
        let call = HttpInput {
            method: Method::GET,
            target: "/api/v1/".parse().unwrap(),
            headers: HeaderMap::new(),
            body: RequestBody(Zeroizing::new(Vec::new())),
            browser_principal: None,
            api_credential: None,
            status_upgrade: false,
            projection: false,
        };
        let (reply, ()) = tokio::join!(api.call(call, None), async {
            let request = loop {
                if let Some(request) = inbox.try_recv() {
                    break request;
                }
                tokio::task::yield_now().await;
            };
            assert_eq!(request.actor, queue.actor);
            if let Some(previous) = &lease {
                assert!(request.connection.same_connection(previous));
            }
            lease = Some(request.connection.clone());
            request.respond(Response::new(b"admitted".to_vec()));
        });
        let CoordinatorReply::Http(answer) = reply.unwrap() else {
            panic!()
        };
        assert_eq!(answer.body(), b"admitted");
    }
    let proof = lease.unwrap();
    assert!(proof.is_alive());
    drop(api);
    tokio::time::timeout(Duration::from_secs(1), server)
        .await
        .unwrap()
        .unwrap();
    assert!(!proof.is_alive());
    assert!(inbox.try_recv().is_none());
}

#[tokio::test]
async fn station_status_stream_restarts_with_a_snapshot_then_releases_the_subscription() {
    use rptadv_station_ipc::service_uid;
    use tokio::net::UnixStream;

    let queue = Queue::new();
    let (service, mut inbox) = StationIngress::new(queue.state.lock().unwrap().trust().unwrap());
    for boot in ["before", "after"] {
        let (api, station) = UnixStream::pair().unwrap();
        let worker = service.clone();
        let server = tokio::spawn(async move { worker.accept(station, service_uid()).await });
        let mut api = http::relay::Peer::connect(api, service_uid(), &queue.chain)
            .await
            .unwrap();
        let request = HttpInput {
            method: Method::GET,
            target: "/api/v1/status/stream/".parse().unwrap(),
            headers: HeaderMap::new(),
            body: RequestBody(Zeroizing::new(Vec::new())),
            browser_principal: None,
            api_credential: None,
            status_upgrade: true,
            projection: false,
        };
        let (publisher, stream) = StatusStream::new(
            boot.to_owned(),
            vec![serde_json::json!({"site":boot})],
            None,
        );
        let (reply, ()) = tokio::join!(api.call(request, None), async {
            loop {
                if let Some(subscribe) = inbox.try_recv() {
                    subscribe.respond_status_stream(stream);
                    break;
                }
                tokio::task::yield_now().await;
            }
        });
        assert!(matches!(reply, Ok(CoordinatorReply::Status(()))));
        let mut feed = api.subscribe();
        let status::Frame {
            message, reason, ..
        } = feed.frame(1).await.unwrap();
        let opening = message.into_text().unwrap();
        assert!(opening.contains("snapshot") && opening.contains(boot));
        assert!(reason.is_none());
        // A live stream has its own lifetime. All request slots must be
        // available even when the published status connection stays open.
        let mut peers = Vec::new();
        for _ in 0..CONNECTIONS {
            let (api, station) = UnixStream::pair().unwrap();
            let worker = service.clone();
            let job = tokio::spawn(async move { worker.accept(station, service_uid()).await });
            let control = http::relay::Peer::connect(api, service_uid(), &queue.chain)
                .await
                .unwrap();
            peers.push((control, job));
        }
        for (control, job) in peers {
            drop(control);
            job.await.unwrap();
        }
        assert!(publisher.event(Arc::new(serde_json::json!({"event":"switch"}))));
        assert!(
            feed.frame(2)
                .await
                .unwrap()
                .message
                .into_text()
                .unwrap()
                .contains("switch")
        );
        drop(feed);
        tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
        assert!(!publisher.is_open());
    }
}

#[tokio::test]
async fn private_listener_retries_accept_failures_and_reports_recovery() {
    use tokio::net::UnixStream;
    let queue = Queue::new();
    let (service, _inbox) = StationIngress::new(queue.state.lock().unwrap().trust().unwrap());
    let health = Arc::new(Health::default());
    let (stop, stopped) = oneshot::channel();
    let mut attempts = 0;
    let accept = async || {
        attempts += 1;
        match attempts {
            1 => Err(std::io::ErrorKind::OutOfMemory.into()),
            2 => {
                let (stream, _peer) = UnixStream::pair()?;
                Ok((stream, _peer.local_addr()?))
            }
            _ => std::future::pending().await,
        }
    };
    let monitor = async {
        tokio::time::sleep(Duration::from_millis(80)).await;
        stop.send(()).unwrap();
    };
    tokio::join!(
        service.serve(
            accept,
            rptadv_station_ipc::service_uid(),
            stopped,
            health.clone()
        ),
        monitor
    );
    let report = health.take();
    assert!(!report.accept_unavailable());
    assert_eq!(
        report.events().collect::<Vec<_>>(),
        [
            TransportEvent::AcceptFailed,
            TransportEvent::AcceptRecovered
        ]
    );
}

#[tokio::test]
async fn exhausted_or_unauthorized_api_connections_cannot_claim_a_request() {
    use rptadv_station_ipc::service_uid;
    use tokio::net::UnixStream;
    let queue = Queue::new();
    let (service, mut inbox) = StationIngress::new(queue.state.lock().unwrap().trust().unwrap());
    let mut held = Vec::new();
    for _ in 0..CONNECTIONS {
        let (api, station) = UnixStream::pair().unwrap();
        let worker = service.clone();
        let server = tokio::spawn(async move { worker.accept(station, service_uid()).await });
        let peer = http::relay::Peer::connect(api, service_uid(), &queue.chain)
            .await
            .unwrap();
        held.push((peer, server));
    }
    for uid in [service_uid(), service_uid() ^ 1] {
        let (api, station) = UnixStream::pair().unwrap();
        let ((), reply) = tokio::join!(
            service.accept(station, uid),
            http::relay::Peer::connect(api, service_uid(), &queue.chain)
        );
        assert!(reply.is_err());
        if let Some((peer, server)) = held.pop() {
            drop(peer);
            server.await.unwrap();
        }
    }
    assert!(inbox.try_recv().is_none());
}

#[tokio::test]
async fn station_rotates_public_pins_without_restarting_or_changing_authority() {
    use serde_json::json;
    let fixture = pki::Pki::new();
    let path = fixture.0.join("pins.json");
    let mut profile: serde_json::Value = serde_json::from_slice(include_bytes!(
        "../../../../examples/rpt_advanced.service.json"
    ))
    .unwrap();
    profile["refresh_client_pins"] = json!(true);
    profile["clients"][0]["browser_principal_proxy"] = json!(true);
    let profile = TransportProfile::decode(&serde_json::to_vec(&profile).unwrap()).unwrap();
    let queue = Queue::new();
    let trust = queue.state.lock().unwrap().trust().unwrap();
    let (mut service, inbox) = StationIngress::new(trust);
    let mut pins = profile
        .refresh_source(vec![fixture.cert("client")])
        .unwrap();
    pins.path = path.clone();
    service.watch_pins(pins);
    let active = || inbox.0.lock().unwrap().trust().unwrap();
    let before = active();
    assert!(service.refresh_pins().await.is_err());
    for rejected in [
        Vec::new(),
        vec![b' '; 16385],
        b"null".to_vec(),
        br#"{"x":1,"x":2}"#.to_vec(),
        serde_json::to_vec(&json!({"other": vec![0u8; 32]})).unwrap(),
        serde_json::to_vec(&json!({"operator-leaf": vec![0u8; 32], "extra": vec![1u8; 32]}))
            .unwrap(),
    ] {
        std::fs::write(&path, rejected).unwrap();
        assert!(service.refresh_pins().await.is_err());
        assert!(Arc::ptr_eq(&active(), &before));
    }
    let leaf = fixture.cert("cli");
    let pin = ServiceTrust::leaf_pin(&leaf);
    for next in [pin, [5; 32], pin] {
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({"operator-leaf":next})).unwrap(),
        )
        .unwrap();
        service.refresh_pins().await.unwrap();
        let trust = active();
        assert_eq!(
            trust.allows_browser_principal(std::slice::from_ref(&leaf)),
            next == pin
        );
        assert_eq!(
            trust
                .identify(std::slice::from_ref(&leaf), UnixTime::now())
                .is_some(),
            next == pin
        );
        service.refresh_pins().await.unwrap();
        assert!(Arc::ptr_eq(&trust, &active()));
    }
    drop(inbox);
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({"operator-leaf": vec![6u8; 32]})).unwrap(),
    )
    .unwrap();
    assert!(service.refresh_pins().await.is_err());
}

#[tokio::test]
async fn station_rechecks_proxy_pins_and_rejects_an_unknown_leaf_before_queueing() {
    use rptadv_station_ipc::service_uid;
    use tokio::net::UnixStream;
    let queue = Queue::new();
    let (service, mut inbox) = StationIngress::new(queue.state.lock().unwrap().trust().unwrap());
    for known in [true, false] {
        let (api, station) = UnixStream::pair().unwrap();
        let worker = service.clone();
        let server = tokio::spawn(async move { worker.accept(station, service_uid()).await });
        let chain = if known {
            queue.chain.clone()
        } else {
            Arc::from([queue.ca.clone()])
        };
        let mut api = http::relay::Peer::connect(api, service_uid(), &chain)
            .await
            .unwrap();
        let result = api
            .call(
                HttpInput {
                    method: Method::GET,
                    target: "/api/v1/".parse().unwrap(),
                    headers: HeaderMap::new(),
                    body: RequestBody(Zeroizing::new(Vec::new())),
                    browser_principal: None,
                    api_credential: Some(Zeroizing::new("rptadv_test".into())),
                    status_upgrade: false,
                    projection: false,
                },
                None,
            )
            .await;
        if known {
            assert!(matches!(result, Ok(CoordinatorReply::Http(reply)) if reply.status()==403));
        } else {
            assert!(result.is_err());
        }
        assert!(inbox.try_recv().is_none());
        drop(api);
        server.await.unwrap();
    }
}

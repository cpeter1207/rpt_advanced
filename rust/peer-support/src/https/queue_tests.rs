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
    let server = rustls::ServerConnection::new(config).unwrap();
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

//! Exercise signaling ownership with real principals admitted through one proxy leaf.
use super::*;
use rptadv_peer_support::https::{
    AdmittedRequest, CertificateDer, CoordinatorInbox, Listener, OriginPolicy, PrivateKeyDer,
    Response, ServerIdentity, ServiceId, ServiceTrust,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

pub(super) struct BrowserFixture {
    listener: Listener,
    inbox: CoordinatorInbox,
    temp: Temp,
}

pub(super) fn browser_fixture() -> BrowserFixture {
    let path = Command::new("mktemp").arg("-d").output().unwrap();
    assert!(path.status.success());
    let temp = Temp(String::from_utf8(path.stdout).unwrap().trim().into());
    assert!(
        Command::new("sh")
            .arg("-c")
            .arg(include_str!("../../../../peer-support/tests/https-pki.sh"))
            .arg("https-pki.sh")
            .arg(&temp.0)
            .output()
            .unwrap()
            .status
            .success()
    );
    fn certificate(dir: &Path, file: &str) -> CertificateDer<'static> {
        let der = Command::new("openssl")
            .args(["x509", "-outform", "DER", "-in"])
            .arg(dir.join(file))
            .output()
            .unwrap();
        assert!(der.status.success());
        CertificateDer::from(der.stdout)
    }
    let key = Command::new("openssl")
        .args(["pkcs8", "-topk8", "-nocrypt", "-outform", "DER", "-in"])
        .arg(temp.0.join("server.key"))
        .output()
        .unwrap();
    assert!(key.status.success());
    let proxy_pin = ServiceTrust::leaf_pin(&certificate(&temp.0, "nginx.pem"));
    let trust = ServiceTrust::new(
        vec![certificate(&temp.0, "client.pem")],
        vec![(proxy_pin, ServiceId::new("fixture-proxy").unwrap())],
    )
    .unwrap()
    .with_browser_principal_proxies([proxy_pin])
    .unwrap();
    let (listener, inbox) = Listener::start(
        "127.0.0.1:0".parse().unwrap(),
        ServerIdentity::new(
            vec![certificate(&temp.0, "server.pem")],
            PrivateKeyDer::try_from(key.stdout).unwrap(),
        ),
        trust,
        OriginPolicy::new(vec!["localhost".into()], Vec::new()).unwrap(),
    )
    .unwrap();
    BrowserFixture {
        listener,
        inbox,
        temp,
    }
}

impl BrowserFixture {
    pub(super) fn request<T>(
        &mut self,
        identity: Option<(&str, &str)>,
        method: &str,
        path: &str,
        body: Option<&str>,
        handle: impl FnOnce(AdmittedRequest) -> T,
    ) -> T {
        self.response(identity, method, path, body, handle).0
    }

    pub(super) fn response<T>(
        &mut self,
        identity: Option<(&str, &str)>,
        method: &str,
        path: &str,
        body: Option<&str>,
        handle: impl FnOnce(AdmittedRequest) -> T,
    ) -> (T, u16) {
        let (curl, request) = self.begin(identity, method, path, body);
        let result = handle(request);
        let output = curl.wait_with_output().unwrap();
        assert!(output.status.success());
        (
            result,
            std::str::from_utf8(&output.stdout)
                .unwrap()
                .parse()
                .unwrap(),
        )
    }

    pub(super) fn begin(
        &mut self,
        identity: Option<(&str, &str)>,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> (std::process::Child, AdmittedRequest) {
        let mut curl = Command::new("curl");
        curl.args([
            "--silent",
            "--show-error",
            "--max-time",
            "5",
            "--noproxy",
            "*",
            "--request",
            method,
        ])
        .args(["--header", "Host: localhost", "--cacert"])
        .arg(self.temp.0.join("backend.pem"))
        .arg("--cert")
        .arg(self.temp.0.join("nginx.pem"))
        .arg("--key")
        .arg(self.temp.0.join("nginx.key"));
        if let Some((subject, username)) = identity {
            curl.args([
                "--header",
                "X-Rpt-Advanced-Oidc-Issuer: https://fixture.local/realms/test",
                "--header",
                &format!("X-Rpt-Advanced-Oidc-Subject: {subject}"),
                "--header",
                &format!("X-Rpt-Advanced-Linux-Username: {username}"),
            ]);
        }
        if let Some(body) = body {
            curl.args([
                "--header",
                "Content-Type: application/hal+json",
                "--data-binary",
                body,
            ]);
        }
        let mut curl = curl
            .arg(format!(
                "https://localhost:{}{path}",
                self.listener.local_addr().port()
            ))
            .args(["--output", "/dev/null", "--write-out", "%{http_code}"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        let request = loop {
            if let Some(request) = self.inbox.try_recv() {
                break request;
            }
            if let Some(status) = curl.try_wait().unwrap() {
                let output = curl.wait_with_output().unwrap();
                panic!(
                    "fixture request {method} {path} exited before admission: {status}; HTTP status {}",
                    String::from_utf8_lossy(&output.stdout)
                );
            }
            assert!(
                Instant::now() < deadline,
                "browser principal did not arrive"
            );
            thread::sleep(Duration::from_millis(2));
        };
        (curl, request)
    }
}

pub(in crate::management) fn principals() -> [BrowserPrincipal; 2] {
    let mut fixture = browser_fixture();
    ["first-browser", "second-browser"].map(|subject| {
        fixture.request(Some((subject, subject)), "GET", "/", None, |request| {
            let principal = request.browser_principal().unwrap().clone();
            request.respond(Response::builder().status(204).body(Vec::new()).unwrap());
            principal
        })
    })
}

fn material(bytes: &[u8]) -> SecretBytes {
    SecretBytes::new(bytes.to_vec())
}

fn book_candidate(
    book: &mut Book,
    access: Access<'_>,
    key: WorkKey,
    sequence: usize,
    contents: Option<SecretBytes>,
) -> Result<Option<CandidateWork>, Fault> {
    let mut submitted = None;
    book.candidate(access, key, sequence, contents, |work| {
        submitted = Some(work);
        Ok(true)
    })?;
    Ok(submitted)
}

fn check_browser_candidate_capacity(
    book: &mut Book,
    access: Access<'_>,
    key: WorkKey,
    approval: Approval,
) {
    let candidate = |sequence: usize| {
        let port = 50_000 + sequence;
        material(format!("candidate:1 1 UDP 2130706431 127.0.0.1 {port} typ host").as_bytes())
    };
    for sequence in 0..MAX_CANDIDATES {
        let work = book_candidate(book, access, key, sequence, Some(candidate(sequence)))
            .unwrap()
            .unwrap();
        assert_eq!(work.key.sequence, sequence);
        book.acknowledge_candidate(work.key, access.active, access.now)
            .unwrap();
    }

    // The terminal marker needs a new slot. Replaying the last accepted entry does not.
    assert!(matches!(
        book_candidate(book, access, key, MAX_CANDIDATES, None),
        Err(Fault::TooLarge)
    ));
    let last = MAX_CANDIDATES - 1;
    assert!(
        book_candidate(book, access, key, last, Some(candidate(last)))
            .unwrap()
            .is_none()
    );

    // The station still publishes its own host candidate and terminal marker.
    let local = b"candidate:1 1 UDP 2130706431 127.0.0.1 51000 typ host";
    book.local_candidate(key, access.active, access.now, 0, Some(material(local)))
        .unwrap();
    book.local_candidate(key, access.active, access.now, 1, None)
        .unwrap();
    assert!(
        matches!(book.local_candidates(access, key).unwrap(), [Some(value), None] if value.expose_bytes() == local)
    );

    let next = book
        .restart(access, key, approval, material(b"new offer"))
        .unwrap()
        .key;
    assert_eq!(next.session, key.session);
    assert_eq!(next.ice_generation, key.ice_generation + 1);
    assert!(book.local_candidates(access, next).unwrap().is_empty());
    for sequence in 0..MAX_CANDIDATES {
        book.local_candidate(
            next,
            access.active,
            access.now,
            sequence,
            Some(candidate(sequence)),
        )
        .unwrap();
    }
    assert_eq!(
        book.local_candidate(next, access.active, access.now, MAX_CANDIDATES, None),
        Err(Fault::TooLarge)
    );
    book.local_candidate(next, access.active, access.now, last, Some(candidate(last)))
        .unwrap();
    assert_eq!(
        book.local_candidates(access, next).unwrap().len(),
        MAX_CANDIDATES
    );
    let end = book_candidate(book, access, next, 0, None)
        .unwrap()
        .unwrap();
    book.acknowledge_candidate(end.key, access.active, access.now)
        .unwrap();
}

#[test]
fn webrtc_session_work_binds_browser_port_runtime_and_ice_generation() {
    let [principal, other] = principals();
    let port = fresh().unwrap();
    let now = Instant::now();
    let until = now + Duration::from_secs(1);
    let active = Observed {
        status_ready: true,
        active_revision: Some("revision-1".into()),
        owners: [(port, 42)].into(),
        ..Observed::default()
    };
    let first = Access {
        principal: &principal,
        active: &active,
        now,
    };
    let second = Access {
        principal: &other,
        ..first
    };
    let receive = Approval {
        direction: Direction::ReceiveOnly,
        until,
    };
    let mut book = Book::default();
    assert_eq!(
        book.offer(
            first,
            port,
            Direction::Transceive,
            receive,
            material(b"offer")
        )
        .err(),
        Some(Fault::Forbidden)
    );
    assert!(matches!(
        book.offer(
            first,
            port,
            Direction::ReceiveOnly,
            Approval {
                until: now,
                ..receive
            },
            material(b"offer")
        ),
        Err(Fault::Forbidden)
    ));
    let offer_receive = |book: &mut Book| {
        book.offer(
            first,
            port,
            Direction::ReceiveOnly,
            receive,
            material(b"offer"),
        )
        .unwrap()
    };
    let mut gathering = Book::default();
    let gathered = offer_receive(&mut gathering).key;
    check_browser_candidate_capacity(&mut gathering, first, gathered, receive);

    // A reload can close the station gate while retaining the same port, revision and owner.
    let interrupted = offer_receive(&mut book).key;
    let collision = crate::management::graph::with_next_test_id(interrupted.session, || {
        book.offer(
            second,
            port,
            Direction::ReceiveOnly,
            receive,
            material(b"offer"),
        )
    });
    assert!(matches!(collision, Err(Fault::Unavailable)));
    assert!(matches!(
        book.state(first, interrupted),
        Ok(State::Pending(None))
    ));
    let paused = Observed {
        status_ready: false,
        ..active.clone()
    };
    assert!(matches!(
        book.offer(
            Access {
                active: &paused,
                ..first
            },
            port,
            Direction::ReceiveOnly,
            receive,
            material(b"offer")
        ),
        Err(Fault::Unavailable)
    ));
    let mut withdrawals = Vec::new();
    book.sweep(&paused, now, |key| withdrawals.push(key));
    // Answers and local trickle receipts may already be in flight when control resumes.
    assert_eq!(
        book.answer_ready(interrupted, &active, now, material(b"v=0\r\n")),
        Err(Fault::Gone)
    );
    assert_eq!(
        book.local_candidate(interrupted, &active, now, 0, None),
        Err(Fault::Gone)
    );
    book.sweep(&active, now, |key| withdrawals.push(key));
    assert_eq!(withdrawals, [interrupted]);
    let state = book.state(first, interrupted).unwrap();
    let api = crate::management::Api::with_webrtc("/api/v1", true).unwrap();
    let closed = serde_json::to_value(
        hal::session_document(&api, fresh().unwrap(), interrupted, state).unwrap(),
    )
    .unwrap();
    assert_eq!(closed["phase"], "closed");
    assert!(closed.get("answer").is_none());
    assert!(closed["_links"].get("rpt:webrtc-candidates").is_none());

    let offer = offer_receive(&mut book);
    let key = offer.key;
    assert_ne!(key.session, interrupted.session);
    assert_eq!(offer.direction, Direction::ReceiveOnly);
    assert_eq!(offer.sdp.expose_bytes(), b"offer");
    assert!(matches!(book.state(first, key), Ok(State::Pending(None))));
    assert!(matches!(book.state(second, key), Err(Fault::Forbidden)));
    assert!(matches!(
        book.state(
            first,
            WorkKey {
                port: fresh().unwrap(),
                ..key
            }
        ),
        Err(Fault::Forbidden)
    ));

    assert_eq!(
        book_candidate(
            &mut book,
            first,
            key,
            0,
            Some(SecretBytes::new(vec![0; MAX_CANDIDATE_BYTES + 1]))
        )
        .err(),
        Some(Fault::TooLarge)
    );
    let wrong_port = WorkKey {
        port: fresh().unwrap(),
        ..key
    };
    assert_eq!(
        book.answer_ready(wrong_port, &active, now, material(b"answer")),
        Err(Fault::Forbidden)
    );
    assert!(matches!(book.state(first, key), Ok(State::Pending(None))));
    let candidate = book_candidate(&mut book, first, key, 0, Some(material(b"candidate-a")))
        .unwrap()
        .unwrap();
    assert_eq!(
        candidate.contents.as_ref().unwrap().expose_bytes(),
        b"candidate-a"
    );
    assert!(
        book_candidate(&mut book, first, key, 0, Some(material(b"candidate-a")))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        book_candidate(&mut book, first, key, 0, Some(material(b"different"))).err(),
        Some(Fault::Conflict)
    );
    assert_eq!(
        book_candidate(&mut book, first, key, 2, None).err(),
        Some(Fault::Conflict)
    );
    let end = book_candidate(&mut book, first, key, 1, None)
        .unwrap()
        .unwrap();
    assert!(end.contents.is_none());
    assert_eq!(
        book_candidate(&mut book, first, key, 2, None).err(),
        Some(Fault::Conflict)
    );
    assert_eq!(
        book.acknowledge_candidate(end.key, &active, now),
        Err(Fault::Conflict)
    );
    book.acknowledge_candidate(candidate.key, &active, now)
        .unwrap();
    book.acknowledge_candidate(candidate.key, &active, now)
        .unwrap();
    book.acknowledge_candidate(end.key, &active, now).unwrap();

    assert_eq!(book.activate(key, &active, now), Err(Fault::Conflict));
    assert_eq!(
        book.acknowledge_candidate(
            CandidateKey {
                offer: key,
                sequence: 2
            },
            &active,
            now
        ),
        Err(Fault::Conflict)
    );
    assert_eq!(
        book.local_candidate(key, &active, now, 1, None),
        Err(Fault::Conflict)
    );
    assert!(book.local_candidates(first, key).unwrap().is_empty());
    // Replaying the station's complete trickle list publishes each entry once.
    let local = b"candidate:1 1 UDP 2130706431 127.0.0.1 50000 typ host";
    for _ in 0..2 {
        book.local_candidate(key, &active, now, 0, Some(material(local)))
            .unwrap();
        book.local_candidate(key, &active, now, 1, None).unwrap();
        book.answer_ready(key, &active, now, material(b"answer"))
            .unwrap();
    }
    assert_eq!(
        book.local_candidate(key, &active, now, 2, Some(material(local))),
        Err(Fault::Conflict)
    );
    assert_eq!(
        book.answer_ready(key, &active, now, material(b"different answer")),
        Err(Fault::Conflict)
    );
    assert!(matches!(
        book.local_candidates(first, key).unwrap(),
        [Some(candidate), None] if candidate.expose_bytes() == local
    ));
    assert!(matches!(
        book.state(first, key),
        Ok(State::Pending(Some(sdp))) if sdp.expose_bytes() == b"answer"
    ));
    book.activate(key, &active, now).unwrap();
    book.answer_ready(key, &active, now, material(b"answer"))
        .unwrap();
    assert_eq!(
        book.answer_ready(key, &active, now, material(b"different answer")),
        Err(Fault::Conflict)
    );
    book.activate(key, &active, now).unwrap();
    assert!(
        matches!(book.state(first, key), Ok(State::Active(sdp)) if sdp.expose_bytes() == b"answer")
    );
    assert_eq!(
        book.restart(second, key, receive, material(b"another offer"))
            .err(),
        Some(Fault::Forbidden)
    );
    assert_eq!(
        book.restart(first, key, receive, material(b"")).err(),
        Some(Fault::Invalid)
    );
    assert!(matches!(book.state(first, key), Ok(State::Active(_))));
    let renewed = book
        .restart(first, key, receive, material(b"another offer"))
        .unwrap();
    assert_eq!(renewed.key.session, key.session);
    assert!(renewed.key.ice_generation > key.ice_generation);
    assert!(
        book.local_candidates(first, renewed.key)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        book.current_key(first, port, key.session)
            .unwrap()
            .ice_generation,
        renewed.key.ice_generation
    );
    assert!(matches!(
        book.state(first, renewed.key),
        Ok(State::Pending(None))
    ));
    assert_eq!(book.activate(key, &active, now), Err(Fault::Conflict));
    assert_eq!(
        book.acknowledge_candidate(candidate.key, &active, now),
        Err(Fault::Conflict)
    );
    assert_eq!(book.revoke(key), Err(Fault::Conflict));

    let later = now + Duration::from_millis(1);
    let extended = Approval {
        until: until + Duration::from_secs(1),
        ..receive
    };
    book.renew(
        Access {
            now: later,
            ..first
        },
        renewed.key,
        extended,
    )
    .unwrap();
    assert!(matches!(
        book.state(
            Access {
                now: until,
                ..first
            },
            renewed.key
        ),
        Ok(State::Pending(None))
    ));
    book.close(first, renewed.key).unwrap();
    book.close(first, renewed.key).unwrap();
    assert!(matches!(book.state(first, renewed.key), Ok(State::Closed)));
    assert_eq!(book.activate(renewed.key, &active, now), Err(Fault::Gone));

    let transceive = Approval {
        direction: Direction::Transceive,
        until,
    };
    let tx = book
        .offer(
            first,
            port,
            Direction::Transceive,
            transceive,
            material(b"offer"),
        )
        .unwrap();
    assert_eq!(book.renew(first, tx.key, receive), Err(Fault::Forbidden));
    assert!(matches!(book.state(first, tx.key), Ok(State::Closed)));
    let revoked = offer_receive(&mut book);
    book.revoke(revoked.key).unwrap();
    assert!(matches!(book.state(first, revoked.key), Ok(State::Closed)));

    let expired = offer_receive(&mut book);
    assert_eq!(book.activate(expired.key, &active, until), Err(Fault::Gone));
    let stale = offer_receive(&mut book);
    let new_owner = Observed {
        owners: [(port, 43)].into(),
        ..active.clone()
    };
    assert_eq!(book.activate(stale.key, &new_owner, now), Err(Fault::Gone));
    let old_revision = offer_receive(&mut book);
    let new_revision = Observed {
        active_revision: Some("revision-2".into()),
        ..active.clone()
    };
    let mut retired = Vec::new();
    book.sweep(&new_revision, now, |key| retired.push(key));
    assert!(retired.contains(&old_revision.key));
    assert!(matches!(
        book.state(first, old_revision.key),
        Ok(State::Closed)
    ));
    let old = retired.len();
    book.sweep(&active, extended.until, |key| retired.push(key));
    assert_eq!(retired.len(), old);
    assert!(book.0.is_empty());
}

#[test]
fn webrtc_hal_keeps_wire_state_typed_and_unregistered() {
    let offer = hal::offer(br#"{"direction":"receive_only","offer":"v=0\r\n"}"#).unwrap();
    assert_eq!(offer.direction, Direction::ReceiveOnly);
    assert_eq!(offer.sdp.expose_bytes(), b"v=0\r\n");
    assert_eq!(
        hal::offer(br#"{"direction":"receive_only","offer":"first","offer":"second"}"#).err(),
        Some(Fault::Malformed)
    );
    assert_eq!(
        hal::offer(br#"{"direction":"transceive","offer":"v=0","principal":"forged"}"#).err(),
        Some(Fault::Invalid)
    );
    assert!(matches!(
        hal::update(br#"{"action":"renew","ice_generation":"2"}"#),
        Ok(hal::Update::Renew { ice_generation: 2 })
    ));
    let restart = hal::update(br#"{"action":"restart","ice_generation":"2","offer":"v=0"}"#);
    assert!(matches!(
        restart,
        Ok(hal::Update::Restart { ice_generation: 2, sdp }) if sdp.expose_bytes() == b"v=0"
    ));
    assert_eq!(
        hal::update(br#"{"action":"restart","ice_generation":"02","offer":"v=0"}"#).err(),
        Some(Fault::Invalid)
    );

    let parsed =
        hal::candidate(br#"{"ice_generation":"2","sequence":0,"candidate":"candidate:fixture"}"#)
            .unwrap();
    assert_eq!((parsed.ice_generation, parsed.sequence), (2, 0));
    assert_eq!(
        parsed.contents.unwrap().expose_bytes(),
        b"candidate:fixture"
    );
    let end = hal::candidate(br#"{"ice_generation":"2","sequence":1,"candidate":null}"#).unwrap();
    assert!(end.contents.is_none());
    assert_eq!(hal::close_generation(Some("ice_generation=2")), Ok(2));
    assert_eq!(
        hal::close_generation(Some("ice_generation=0")),
        Err(Fault::Invalid)
    );
    assert_eq!(hal::close_generation(None), Err(Fault::Invalid));

    let api = crate::management::Api::new("/api/v1").unwrap();
    let boot = fresh().unwrap();
    let key = WorkKey {
        session: fresh().unwrap(),
        port: fresh().unwrap(),
        ice_generation: 2,
    };
    let collection = hal::collection_document(&api, key.port);
    let location = hal::collection_link(&api, key.port);
    assert_eq!(collection["_links"]["self"], location);
    assert!(api.lookup(location["href"].as_str().unwrap()).is_err());
    let pending = State::Pending(Some(material(b"v=0\r\n")));
    let result =
        serde_json::to_value(hal::session_document(&api, boot, key, &pending).unwrap()).unwrap();
    assert_eq!(result["phase"], "pending");
    assert_eq!(result["answer"], "v=0\r\n");
    assert_eq!(result["ice_generation"], "2");
    let self_url = result["_links"]["self"]["href"].as_str().unwrap();
    assert!(self_url.contains(&boot.to_string()));
    assert_eq!(
        result["_links"]["rpt:close"]["href"],
        format!("{self_url}?ice_generation=2")
    );
    assert_eq!(result["_links"]["up"], location);

    let items = [
        hal::LocalCandidate {
            sequence: 0,
            candidate: Some("candidate:fixture"),
        },
        hal::LocalCandidate {
            sequence: 1,
            candidate: None,
        },
    ];
    let page = serde_json::to_value(hal::candidate_document(&api, boot, key, &items)).unwrap();
    assert_eq!(page["_links"]["up"], result["_links"]["self"]);
    assert_eq!(
        page["_links"]["self"],
        result["_links"]["rpt:webrtc-candidates"]
    );
    assert_eq!(page["candidates"][0]["sequence"], 0);
    assert!(page["candidates"][1]["candidate"].is_null());

    let closed =
        serde_json::to_value(hal::session_document(&api, boot, key, &State::Closed).unwrap())
            .unwrap();
    assert_eq!(closed["phase"], "closed");
    assert!(closed.get("answer").is_none());
    assert!(closed["_links"].get("rpt:webrtc-candidates").is_none());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dispatch {
    StationCheck,
    Offer,
    Candidate,
    Restart,
    Renew,
}

#[derive(Default)]
struct AsyncFixture {
    receipts: std::collections::VecDeque<Receipt>,
    submissions: usize,
    candidate_full: bool,
    offers: Vec<WorkKey>,
    offered_directions: Vec<Direction>,
    renewed: Vec<WorkKey>,
    restarted: Vec<(WorkKey, WorkKey)>,
    closed: Vec<WorkKey>,
    reject: Option<Dispatch>,
}

impl AsyncFixture {
    fn dispatch(&mut self, operation: Dispatch) -> Result<(), Fault> {
        if self.reject.take_if(|action| *action == operation).is_some() {
            return Err(Fault::Unavailable);
        }
        Ok(())
    }
}

struct FixtureTransport(std::sync::Arc<std::sync::Mutex<AsyncFixture>>);
impl Transport for FixtureTransport {
    fn approve(
        &mut self,
        _: &BrowserPrincipal,
        _: Id,
        direction: Direction,
        revision: &str,
        station_generation: u64,
        now: Instant,
    ) -> Result<Approval, Fault> {
        assert_eq!((revision, station_generation), ("active", 41));
        self.0.lock().unwrap().dispatch(Dispatch::StationCheck)?;
        Ok(Approval {
            direction,
            until: now + Duration::from_secs(20),
        })
    }

    fn offer(
        &mut self,
        work: OfferWork,
        revision: &str,
        station_generation: u64,
        _: Instant,
    ) -> Result<(), Fault> {
        assert_eq!((revision, station_generation), ("active", 41));
        assert_eq!(work.sdp.expose_bytes(), b"v=0");
        let key = work.key;
        let mut fixture = self.0.lock().unwrap();
        fixture.offers.push(key);
        fixture.offered_directions.push(work.direction);
        fixture.dispatch(Dispatch::Offer)?;
        fixture.receipts.extend([
            Receipt::Answer {
                key,
                sdp: material(b"v=0\r\n"),
            },
            Receipt::LocalCandidate {
                key,
                sequence: 0,
                contents: Some(material(b"candidate:local")),
            },
            Receipt::LocalCandidate {
                key,
                sequence: 1,
                contents: None,
            },
        ]);
        Ok(())
    }

    fn restart(&mut self, previous: WorkKey, work: OfferWork, until: Instant) -> Result<(), Fault> {
        {
            let mut fixture = self.0.lock().unwrap();
            fixture.restarted.push((previous, work.key));
            fixture.dispatch(Dispatch::Restart)?;
        }
        self.offer(work, "active", 41, until)
    }

    fn candidate(&mut self, work: CandidateWork) -> Result<bool, Fault> {
        assert_eq!(work.contents.unwrap().expose_bytes(), b"candidate:remote");
        let mut fixture = self.0.lock().unwrap();
        fixture.submissions += 1;
        fixture.dispatch(Dispatch::Candidate)?;
        if std::mem::take(&mut fixture.candidate_full) {
            return Ok(false);
        }
        fixture
            .receipts
            .push_back(Receipt::CandidateAccepted(work.key));
        Ok(true)
    }

    fn renew(&mut self, key: WorkKey, _: Instant) -> Result<(), Fault> {
        let mut fixture = self.0.lock().unwrap();
        fixture.renewed.push(key);
        fixture.dispatch(Dispatch::Renew)
    }

    fn close(&mut self, key: WorkKey) {
        let mut fixture = self.0.lock().unwrap();
        fixture.closed.push(key);
        fixture.receipts.push_back(Receipt::Closed(key));
    }

    fn next_receipt(&mut self) -> Option<Receipt> {
        self.0.lock().unwrap().receipts.pop_front()
    }
}

#[test]
fn webrtc_hal_routes_isolate_browsers_and_drive_exact_async_work() {
    use crate::management::{Api, StatusCode};
    use serde_json::Value;

    let mut browser = browser_fixture();
    let api = Api::with_webrtc("/api/v1", true).unwrap();
    let port = fresh().unwrap();
    let boot = fresh().unwrap();
    let live = Observed {
        status_ready: true,
        active_revision: Some("active".into()),
        owners: [(port, 41)].into(),
        ..Observed::default()
    };
    let fixture = std::sync::Arc::new(std::sync::Mutex::new(AsyncFixture::default()));
    let mut signaling = Signaling::new(boot, Box::new(FixtureTransport(fixture.clone())));
    let mut call = |owner, method, path: &str, body, status| {
        assert!(
            signaling.poll(&live, Instant::now()) || fixture.lock().unwrap().receipts.is_empty()
        );
        browser.request(owner, method, path, body, |request| {
            let (route, params) = api.lookup(request.target.path()).unwrap();
            let reply = signaling.request(&request, route, params, &api, &live, true);
            let (code, data) = match reply {
                Ok(reply) => {
                    assert_eq!(reply.headers()["cache-control"], "no-store");
                    let code = reply.status();
                    let data = serde_json::from_slice::<Value>(reply.body()).unwrap();
                    if code == StatusCode::CREATED {
                        assert_eq!(
                            reply.headers()["location"].to_str().unwrap(),
                            data["_links"]["self"]["href"].as_str().unwrap(),
                        );
                    }
                    request.respond(reply);
                    (code, data)
                }
                Err(fault) => {
                    let code = fault.wire().0;
                    request.respond(Response::builder().status(code).body(Vec::new()).unwrap());
                    (code, Value::Null)
                }
            };
            assert_eq!(code, status);
            data
        })
    };
    let collection = format!("/api/v1/webrtc/ports/{port}/sessions/");
    let alice = Some(("first-browser", "first-browser"));
    let bob = Some(("second-browser", "second-browser"));
    call(None, "GET", &collection, None, StatusCode::FORBIDDEN);
    call(
        alice,
        "GET",
        &format!("{collection}?ice_generation=1"),
        None,
        StatusCode::BAD_REQUEST,
    );
    call(alice, "GET", &collection, None, StatusCode::OK);
    call(
        alice,
        "DELETE",
        &collection,
        None,
        StatusCode::METHOD_NOT_ALLOWED,
    );
    assert!(fixture.lock().unwrap().offers.is_empty());
    let offered = call(
        alice,
        "POST",
        &collection,
        Some(r#"{"direction":"receive_only","offer":"v=0"}"#),
        StatusCode::CREATED,
    );
    assert_eq!(offered["phase"], "pending");
    assert!(offered.get("answer").is_none());
    let session = offered["_links"]["self"]["href"].as_str().unwrap();
    let candidates = offered["_links"]["rpt:webrtc-candidates"]["href"]
        .as_str()
        .unwrap();
    call(bob, "GET", session, None, StatusCode::FORBIDDEN);
    let ready = call(alice, "GET", session, None, StatusCode::OK);
    assert_eq!(ready["answer"], "v=0\r\n");
    assert_eq!(ready["phase"], "pending");
    call(
        alice,
        "POST",
        session,
        Some("{}"),
        StatusCode::METHOD_NOT_ALLOWED,
    );
    assert_eq!(call(alice, "GET", session, None, StatusCode::OK), ready);
    let page = call(alice, "GET", candidates, None, StatusCode::OK);
    assert_eq!(page["candidates"][0]["candidate"], "candidate:local");
    assert!(page["candidates"][1]["candidate"].is_null());
    let ice = Some(r#"{"ice_generation":"1","sequence":0,"candidate":"candidate:remote"}"#);
    fixture.lock().unwrap().candidate_full = true;
    call(
        alice,
        "POST",
        candidates,
        ice,
        StatusCode::SERVICE_UNAVAILABLE,
    );
    assert_eq!(
        call(alice, "GET", session, None, StatusCode::OK)["phase"],
        "pending"
    );
    assert!(fixture.lock().unwrap().closed.is_empty());
    for _ in 0..2 {
        call(alice, "POST", candidates, ice, StatusCode::OK);
    }
    {
        let mut provider = fixture.lock().unwrap();
        assert_eq!(provider.submissions, 2);
        let current = provider.offers[0];
        provider.receipts.push_back(Receipt::Attached(current));
    }
    let active = call(alice, "GET", session, None, StatusCode::OK);
    assert_eq!(active["phase"], "active");
    for body in [
        r#"[{"action":"renew","ice_generation":"1"}]"#,
        r#"{"action":"restart","ice_generation":"1","answer":"v=0"}"#,
    ] {
        call(
            alice,
            "PUT",
            session,
            Some(body),
            StatusCode::UNPROCESSABLE_ENTITY,
        );
        assert_eq!(call(alice, "GET", session, None, StatusCode::OK), active);
    }
    {
        let provider = fixture.lock().unwrap();
        assert!(provider.renewed.is_empty());
        assert!(provider.restarted.is_empty());
        assert!(provider.closed.is_empty());
    }
    call(
        alice,
        "PUT",
        session,
        Some(r#"{"action":"renew","ice_generation":"1"}"#),
        StatusCode::OK,
    );
    let restarted = call(
        alice,
        "PUT",
        session,
        Some(r#"{"action":"restart","ice_generation":"1","offer":"v=0"}"#),
        StatusCode::OK,
    );
    assert_eq!(restarted["ice_generation"], "2");
    assert!(restarted.get("answer").is_none());
    call(alice, "POST", candidates, ice, StatusCode::CONFLICT);
    let current = restarted["_links"]["rpt:close"]["href"].as_str().unwrap();
    let prior = offered["_links"]["rpt:close"]["href"].as_str().unwrap();
    call(alice, "DELETE", prior, None, StatusCode::CONFLICT);
    call(bob, "DELETE", current, None, StatusCode::FORBIDDEN);
    for _ in 0..2 {
        let closed = call(alice, "DELETE", current, None, StatusCode::OK);
        assert_eq!(closed["phase"], "closed");
        assert!(closed.get("answer").is_none());
    }
    {
        let provider = fixture.lock().unwrap();
        assert_eq!(provider.offered_directions, [Direction::ReceiveOnly; 2]);
        assert_eq!(provider.renewed, provider.offers[..1]);
        assert_eq!(
            provider.restarted,
            [(provider.offers[0], provider.offers[1])]
        );
        assert_eq!(provider.closed, provider.offers[1..]);
    }

    let offer = Some(r#"{"direction":"receive_only","offer":"v=0"}"#);
    let closed_before = fixture.lock().unwrap().closed.len();
    fixture.lock().unwrap().reject = Some(Dispatch::Offer);
    call(
        alice,
        "POST",
        &collection,
        offer,
        StatusCode::SERVICE_UNAVAILABLE,
    );
    {
        let provider = fixture.lock().unwrap();
        assert_eq!(
            provider.closed[closed_before..],
            [*provider.offers.last().unwrap()]
        );
    }

    for rejected in [
        Dispatch::Candidate,
        Dispatch::Restart,
        Dispatch::StationCheck,
        Dispatch::Renew,
    ] {
        let opened = call(alice, "POST", &collection, offer, StatusCode::CREATED);
        let session = opened["_links"]["self"]["href"].as_str().unwrap();
        let (key, closed_before) = {
            let mut provider = fixture.lock().unwrap();
            provider.reject = Some(rejected);
            (*provider.offers.last().unwrap(), provider.closed.len())
        };
        let (method, path, body) = match rejected {
            Dispatch::Candidate => (
                "POST",
                opened["_links"]["rpt:webrtc-candidates"]["href"]
                    .as_str()
                    .unwrap(),
                ice,
            ),
            Dispatch::Restart => (
                "PUT",
                session,
                Some(r#"{"action":"restart","ice_generation":"1","offer":"v=0"}"#),
            ),
            Dispatch::StationCheck | Dispatch::Renew => (
                "PUT",
                session,
                Some(r#"{"action":"renew","ice_generation":"1"}"#),
            ),
            Dispatch::Offer => unreachable!("initial offer refusal handled separately"),
        };
        call(alice, method, path, body, StatusCode::SERVICE_UNAVAILABLE);
        if rejected == Dispatch::StationCheck {
            // The native owner can withdraw after the HAL cut. Its last attachment
            // observation must not reopen the session or forward the renewal.
            let mut provider = fixture.lock().unwrap();
            assert!(!provider.renewed.contains(&key));
            provider.receipts.push_back(Receipt::Attached(key));
        }
        assert_eq!(
            call(alice, "GET", session, None, StatusCode::OK)["phase"],
            "closed",
            "{rejected:?}"
        );
        let provider = fixture.lock().unwrap();
        let closed = &provider.closed[closed_before..];
        if rejected == Dispatch::Restart {
            let &(previous, next) = provider.restarted.last().unwrap();
            assert_eq!(previous, key);
            assert_eq!(next.ice_generation, key.ice_generation + 1);
            assert_eq!(closed, [key, next]);
        } else {
            assert_eq!(closed, [key], "{rejected:?}");
        }
    }

    // A browser keeps its session link while the station coordinator restarts.
    drop(signaling);
    let next_boot = fresh().unwrap();
    let next_provider = std::sync::Arc::new(std::sync::Mutex::new(AsyncFixture::default()));
    let mut restarted =
        Signaling::new(next_boot, Box::new(FixtureTransport(next_provider.clone())));
    let starting = Observed::default();
    let port_url = collection.as_str();
    for (path, body, station, present, status) in [
        (session, None, &starting, false, StatusCode::GONE),
        (port_url, None, &starting, false, StatusCode::NOT_FOUND),
        (
            port_url,
            offer,
            &starting,
            true,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (port_url, offer, &live, true, StatusCode::CREATED),
    ] {
        let method = if body.is_some() { "POST" } else { "GET" };
        browser.request(alice, method, path, body, |request| {
            let (route, params) = api.lookup(request.target.path()).unwrap();
            let reply = restarted
                .request(&request, route, params, &api, station, present)
                .unwrap_or_else(|fault| {
                    Response::builder()
                        .status(fault.wire().0)
                        .body(Vec::new())
                        .unwrap()
                });
            assert_eq!(reply.status(), status);
            if status == StatusCode::CREATED {
                let key = next_provider.lock().unwrap().offers[0];
                assert_eq!(
                    reply.headers()["location"].to_str().unwrap(),
                    hal::session_location(&api, next_boot, key)
                );
            }
            request.respond(reply);
        });
    }
    assert_eq!(
        next_provider.lock().unwrap().offered_directions,
        [Direction::ReceiveOnly]
    );
}

#[test]
fn webrtc_requires_the_port_grant_for_each_media_direction() {
    check_webrtc_port_grants(false);
}

#[test]
fn webrtc_keeps_a_session_when_revalidating_an_unchanged_port_grant() {
    check_webrtc_port_grants(true);
}

fn check_webrtc_port_grants(retain_listener: bool) {
    use crate::management::{
        Api, StatusCode,
        access::{Access as AccountAccess, AccessProvisioning},
    };
    use serde_json::{Value, json};
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        sync::{Arc, Mutex},
    };

    let mut browser = browser_fixture();
    let api = Api::with_webrtc("/api/v1", true).unwrap();
    let port = fresh().unwrap();
    let other_port = fresh().unwrap();
    let listener = fresh().unwrap();
    let boot = fresh().unwrap();
    let socket = browser.temp.0.join("account.sock");
    let broker = UnixListener::bind(&socket).unwrap();
    broker.set_nonblocking(true).unwrap();
    let provisioning: AccessProvisioning = serde_json::from_value(json!({
        "account_socket": socket,
        "issuer": "https://fixture.local/realms/test"
    }))
    .unwrap();
    let replies = [
        ("listener", listener, Some(port), false),
        ("listener", listener, retain_listener.then_some(port), false),
        ("listener", listener, Some(port), false),
        ("operator", fresh().unwrap(), Some(port), true),
        ("other", fresh().unwrap(), Some(other_port), false),
    ];
    let account_service = thread::spawn(move || {
        for (username, account, scope, ptt) in replies {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut socket = loop {
                match broker.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "expected account authority request"
                        );
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("account fixture failed: {error}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut bytes = Vec::new();
            socket.read_to_end(&mut bytes).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"op":"get","username":username})
            );
            let mut grants = vec![json!({"permission":"web_console"})];
            if let Some(scope) = scope {
                grants.push(json!({"permission":"radio_listen","port":scope.to_string()}));
                if ptt {
                    grants.push(json!({"permission":"radio_ptt","port":scope.to_string()}));
                }
            }
            let response = json!({"result":{
                "account_id":account.to_string(), "username":username, "enabled":true,
                "managed":false, "effective_grants":grants
            }});
            socket
                .write_all(&serde_json::to_vec(&response).unwrap())
                .unwrap();
        }
    });

    let live = Observed {
        status_ready: true,
        active_revision: Some("active".into()),
        owners: [(port, 41)].into(),
        ..Observed::default()
    };
    let fixture = Arc::new(Mutex::new(AsyncFixture::default()));
    let mut signaling = Signaling::new(boot, Box::new(FixtureTransport(Arc::clone(&fixture))))
        .with_accounts(Some(Arc::new(AccountAccess::new(provisioning))));
    let mut request = |username, method, path, body, status| {
        browser.request(Some((username, username)), method, path, body, |request| {
            let (route, params) = api.lookup(request.target.path()).unwrap();
            let reply = signaling
                .request(&request, route, params, &api, &live, true)
                .unwrap_or_else(|fault| {
                    Response::builder()
                        .status(fault.wire().0)
                        .body(b"null".to_vec())
                        .unwrap()
                });
            assert_eq!(reply.status(), status);
            let body = serde_json::from_slice::<Value>(reply.body()).unwrap();
            request.respond(reply);
            body
        })
    };
    let collection = format!("/api/v1/webrtc/ports/{port}/sessions/");
    let listen = Some(r#"{"direction":"receive_only","offer":"v=0"}"#);
    let transmit = Some(r#"{"direction":"transceive","offer":"v=0"}"#);
    // The first sweep revalidates the granted offer before the next request.
    let admitted = request("listener", "POST", &collection, listen, StatusCode::CREATED);
    let url = admitted["_links"]["self"]["href"].as_str().unwrap();
    let phase = if retain_listener { "pending" } else { "closed" };
    assert_eq!(
        request("listener", "GET", url, None, StatusCode::OK)["phase"],
        phase
    );
    request(
        "listener",
        "POST",
        &collection,
        transmit,
        StatusCode::FORBIDDEN,
    );
    request(
        "operator",
        "POST",
        &collection,
        transmit,
        StatusCode::CREATED,
    );
    request("other", "POST", &collection, listen, StatusCode::FORBIDDEN);
    account_service.join().unwrap();

    let provider = fixture.lock().unwrap();
    assert_eq!(
        provider.offered_directions,
        [Direction::ReceiveOnly, Direction::Transceive]
    );
    if retain_listener {
        assert!(provider.closed.is_empty());
    } else {
        assert_eq!(provider.closed, provider.offers[..1]);
    }
}

#[test]
fn native_gap82_management_returns_unavailable_for_disconnected_browser_worker() {
    use crate::configuration_transaction::tests::{
        RuntimeFixture, with_confirmed_management_store,
    };
    use crate::management::{Coordinator, ProfileInputs};
    use rptadv_peer_support::sealed_records::KeyId;
    use std::sync::{Arc, Weak};
    with_confirmed_management_store(|store| {
        let transport = super::transport::Sessions::new(
            Weak::new(),
            std::net::Ipv4Addr::LOCALHOST.into(),
            None,
        )
        .unwrap();
        let mut coordinator = Coordinator::for_service_with_access(
            store,
            KeyId::new("example").unwrap(),
            Arc::new(RuntimeFixture::default()),
            ProfileInputs::installed(),
            Some(Provider::Embedded(Box::new(transport))),
            None,
            None,
        )
        .unwrap();
        coordinator.browser_gateway = Some(super::gateway::Gateway::disconnected_for_test());
        let mut client = browser_fixture();
        let path = format!(
            "/api/v1/webrtc/ports/{}/sessions/",
            crate::fixture::station::LOCAL
        );
        let (_, code) = client.response(Some(("alice", "alice")), "GET", &path, None, |req| {
            coordinator.serve(req);
        });
        assert_eq!(code, 503);
        eprintln!("ACTUAL_BROWSER_WORKER_DISCONNECT_RETURNS_UNAVAILABLE");
    });
}

#[test]
fn native_gap83_disabled_gateway_has_no_registered_browser_routes() {
    use crate::configuration_transaction::tests::{
        RuntimeFixture, with_confirmed_management_store,
    };
    use crate::management::{Coordinator, ProfileInputs};
    use rptadv_peer_support::sealed_records::KeyId;
    use std::sync::Arc;
    with_confirmed_management_store(|store| {
        let coordinator = Coordinator::with_profile_inputs(
            store,
            KeyId::new("example").unwrap(),
            "/api/v1",
            Arc::new(RuntimeFixture::default()),
            ProfileInputs::installed(),
        )
        .unwrap();
        let path = format!(
            "/api/v1/webrtc/ports/{}/sessions/",
            crate::fixture::station::LOCAL
        );
        assert!(coordinator.api.lookup(&path).is_err());
        assert!(coordinator.browser_gateway.is_none());
        let mut client = browser_fixture();
        let (_, status) = client.response(Some(("alice", "alice")), "GET", &path, None, |req| {
            coordinator.serve(req);
        });
        assert_eq!(status, 404);
        eprintln!("ACTUAL_DISABLED_GATEWAY_ROUTE_NOT_REGISTERED");
    });
}

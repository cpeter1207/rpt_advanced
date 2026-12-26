//! The authenticated controller client must retain and address all selected
//! accounts. Native transport tests exercise these same operations separately.
use super::*;
use crate::{
    phone::AccountRow,
    selection::{Owner, PhoneHost},
};
use std::{
    io::Read,
    os::unix::net::{UnixListener, UnixStream as Stream},
    sync::mpsc,
    thread,
};

fn receive(stream: &mut Stream) -> Value {
    let mut size = [0; 4];
    stream.read_exact(&mut size).unwrap();
    let mut frame = vec![0; u32::from_be_bytes(size) as usize];
    stream.read_exact(&mut frame).unwrap();
    serde_json::from_slice(&frame).unwrap()
}

fn send(stream: &mut Stream, value: Value) {
    let frame = serde_json::to_vec(&value).unwrap();
    stream
        .write_all(&(frame.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&frame).unwrap();
}

fn host_fixture(incoming: Incoming) -> (PhoneHost, UnixListener, PathBuf) {
    let path = std::env::temp_dir().join(format!("phone-{}", Uuid::new_v4()));
    let listener = UnixListener::bind(&path).unwrap();
    let mut endpoint = Endpoint::systemd();
    endpoint.path = path.clone();
    endpoint.uid = unsafe { libc::geteuid() }; // Process credential query.
    endpoint.pid = std::process::id() as i32;
    endpoint.trial = Trial::Bidirectional(incoming);
    (
        PhoneHost::with_owner(Owner::Gateway(endpoint)),
        listener,
        path,
    )
}

fn row(id: u8) -> PreparedAccount {
    crate::gateway_pcm::tests::account(id, Protocol::Sip)
}

fn select(host: &PhoneHost, rows: Vec<PreparedAccount>) {
    let ticket = host.prepare(rows).unwrap();
    let until = Instant::now() + Duration::from_secs(4);
    while !host.drive(ticket, false).unwrap() {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(2));
    }
    host.release(ticket).unwrap();
}

fn registration_grant(stream: &mut Stream) -> (Uuid, Value) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(receive(stream), json!({"versions":[1]}));
    send(stream, json!({"version":1}));
    let worker = Uuid::new_v4();
    send(stream, json!({"worker":worker.to_string()}));
    let registration = receive(stream);
    assert_eq!(registration["op"], "register_bidirectional");
    let grant = registration["grant"].clone();
    let id = Uuid::parse_str(grant["account_id"].as_str().unwrap()).unwrap();
    assert_eq!(grant["worker"], json!(worker.to_string()));
    (id, grant)
}

fn fake_worker(mut stream: Stream, events: mpsc::Sender<(Uuid, &'static str)>) {
    let (id, grant) = registration_grant(&mut stream);
    events.send((id, "register")).unwrap();
    send(&mut stream, json!({"state":"registered","grant":grant}));
    loop {
        let request = receive(&mut stream);
        assert_eq!(
            request["grant"], grant,
            "a route needs its exact worker grant"
        );
        if request["op"] == "withdraw" {
            events.send((id, "withdraw")).unwrap();
            send(&mut stream, json!({"state":"withdrawn","grant":grant}));
            return;
        }
        if request["op"] == "observe" {
            send(&mut stream, json!({"state":"registered","grant":grant}));
            continue;
        }
        if let Some(poll) = request["op"].get("poll") {
            send(
                &mut stream,
                json!({"grant":grant,"endpoint":poll["endpoint"],"sequence":poll["sequence"],"state":"idle"}),
            );
        } else if let Some(dial) = request["op"].get("dial") {
            events.send((id, "dial")).unwrap();
            send(
                &mut stream,
                json!({"grant":grant,"endpoint":dial["endpoint"],"sequence":dial["sequence"],"state":"refused"}),
            );
        } else {
            panic!("unexpected phone operation");
        }
    }
}

#[test]
fn only_a_confirmed_registration_rejection_allows_the_empty_selection_to_reverse() {
    for exact in [None, Some(false), Some(true)] {
        let (host, listener, path) = host_fixture(Arc::new(|_| panic!("unexpected offer")));
        let worker = thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let (_, mut grant) = registration_grant(&mut stream);
            if let Some(current) = exact {
                if !current {
                    grant["request_id"] = json!(Uuid::new_v4());
                }
                send(
                    &mut stream,
                    json!({"grant":grant,"state":"registration_rejected"}),
                );
            }
        });
        let ticket = host.prepare(vec![row(1)]).unwrap();
        let drive = |reverse| {
            let until = Instant::now() + Duration::from_secs(4);
            loop {
                match host.drive(ticket, reverse) {
                    Ok(false) => {
                        assert!(Instant::now() < until);
                        thread::sleep(Duration::from_millis(2));
                    }
                    done => return done,
                }
            }
        };
        assert_eq!(drive(false), Err(Error::Provider));
        worker.join().unwrap();
        assert_eq!(host.observe(&[1; 16], &[17; 16], 1), Err(Error::Retired));
        assert_eq!(host.release(ticket), Err(Error::Provider));
        if exact == Some(true) {
            assert_eq!(drive(true), Ok(true));
            host.release(ticket).unwrap();
            assert_eq!(host.stop_within(Duration::from_secs(2)), Ok(true));
        } else {
            assert_eq!(drive(true), Err(Error::Provider));
            assert_eq!(host.release(ticket), Err(Error::Provider));
            assert_eq!(host.stop(), Ok(false));
        }
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn coordinator_routes_two_accounts_and_refuses_duplicate_rows() {
    let (host, listener, path) = host_fixture(Arc::new(|_| panic!("fake worker sends no offers")));
    let (send, events) = mpsc::channel();
    let supervisor = thread::spawn(move || {
        let a = listener.accept().unwrap().0;
        let b = listener.accept().unwrap().0;
        thread::scope(|scope| {
            let second = send.clone();
            scope.spawn(move || fake_worker(a, send));
            scope.spawn(move || fake_worker(b, second));
        });
    });
    assert!(matches!(
        host.prepare(vec![row(1), row(1)]),
        Err(Error::Input)
    ));
    select(&host, vec![row(1), row(2)]);
    let first = row(1).account_id();
    let second = row(2).account_id();
    let mut registered = vec![
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
    ];
    registered.sort();
    assert_eq!(registered, [(first, "register"), (second, "register")]);
    for id in [1, 2] {
        assert_eq!(host.observe(&[id; 16], &[id + 16; 16], 1), Ok(2));
    }
    let mut dial = host.begin_dial([2; 16], [18; 16], 1, "742").unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match dial.poll(&host) {
            Ok(None) => {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(2));
            }
            Err(Error::Retired) => break,
            _ => panic!("fixture refused exact selected dial"),
        }
    }
    assert_eq!(
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        (second, "dial")
    );
    assert_eq!(host.observe(&[1; 16], &[17; 16], 1), Ok(2));
    select(&host, vec![]);
    let mut retired = vec![
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
    ];
    retired.sort();
    assert_eq!(retired, [(first, "withdraw"), (second, "withdraw")]);
    assert_eq!(host.stop_within(Duration::from_secs(2)), Ok(true));
    supervisor.join().unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn gateway_dial_windows_preserve_sip_origination_and_existing_iax_limit() {
    assert_eq!(dial_window(Protocol::Sip), Duration::from_secs(35));
    assert_eq!(dial_window(Protocol::Iax2), Duration::from_secs(13));
}

#[test]
fn phone_registration_frame_preserves_private_fields_at_its_exact_bound() {
    let account = PreparedAccount::copy(AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation: 1,
        protocol: Protocol::Iax2,
        server: "127.0.0.1",
        port: 4569,
        username: "line\"one",
        credential: b"fake-test:only",
        jitter_ms: [20, 40, 100],
    })
    .unwrap();
    let grant = json!({"generation":1});
    let trial = Trial::Outbound(Protocol::Iax2);
    let mut frame = [0xa5; 512];
    let count = registration_frame(&account, &grant, &trial, &mut frame).unwrap();
    let expected = json!({
        "op":"register_outbound_iax2","grant":grant,
        "account":{
            "protocol":"iax2","server":"127.0.0.1","port":4569,
            "username":"line\"one","jitter_ms":[20,40,100],
            "credential_b64":STANDARD.encode(b"fake-test:only")
        }
    });
    assert_eq!(
        serde_json::from_slice::<Value>(&frame[..count]).unwrap(),
        expected
    );
    assert_eq!(frame[count], 0xa5);
    let mut exact = vec![0; count];
    assert_eq!(
        registration_frame(&account, &grant, &trial, &mut exact).unwrap(),
        count
    );
    assert_eq!(exact.as_slice(), &frame[..count]);
    let mut short = vec![0; count - 1];
    assert_eq!(
        registration_frame(&account, &grant, &trial, &mut short)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
}

async fn session_pair() -> (Session, Channel<LIMIT>) {
    let (client, worker) = UnixStream::pair().unwrap();
    let uid = unsafe { libc::geteuid() };
    let (client, worker) = tokio::join!(
        Channel::<LIMIT>::connect(client, uid, None),
        Channel::<LIMIT>::negotiate(worker, uid)
    );
    let worker_id = Uuid::from_u128(1);
    let station = Uuid::from_u128(2);
    let session = Session {
        channel: client.unwrap(),
        listener: (0, 0),
        lease: Uuid::from_u128(3),
        grant: json!({"worker":worker_id.to_string(),"station":station.to_string()}),
        row: Arc::new(row(1)),
        sequence: 0,
        media: tokio::task::JoinSet::new(),
        pending: VecDeque::new(),
    };
    (session, worker.unwrap())
}

#[tokio::test]
async fn phone_reply_preserves_refusal_and_rejects_wrong_dialog_identity_or_digits() {
    let (mut session, _worker) = session_pair().await;
    let grant = session.next_endpoint().unwrap();
    let expected = json!({
        "grant":session.grant,"sequence":session.sequence,
        "endpoint":grant.endpoint.to_string(),"state":"refused"
    });
    let progress = Progress::default();
    let mut invalid = expected.clone();
    invalid["status"] = json!(200);
    assert!(matches!(
        session
            .answer(grant.clone(), expected.clone(), invalid, &progress)
            .await,
        Err(error) if error.kind() == ErrorKind::InvalidData
    ));
    let mut refused = expected.clone();
    refused["status"] = json!(486);
    assert!(matches!(
        session
            .answer(grant, expected.clone(), refused, &progress)
            .await,
        Ok(None)
    ));
    // SAFETY: Zero output capacity; status-only copy cannot dereference the pointer.
    assert_eq!(
        unsafe { progress.copy(std::ptr::null_mut(), 0) },
        (0, 486, 0, 0)
    );

    let mut answered = expected.clone();
    answered["state"] = json!("answered");
    answered["call"] = json!(7);
    answered["source"] = json!("127.0.0.1:5060");
    answered["digits"] = json!(64);
    assert_eq!(
        session
            .dialog(&mut expected.clone(), &answered, "answered")
            .unwrap(),
        ("127.0.0.1:5060".parse().unwrap(), 64)
    );
    for (field, invalid) in [
        ("call", json!(0)),
        ("source", json!("not an address")),
        ("digits", json!(32)),
        ("endpoint", json!(Uuid::from_u128(4).to_string())),
    ] {
        let mut bad = answered.clone();
        bad[field] = invalid;
        assert_eq!(
            session
                .dialog(&mut expected.clone(), &bad, "answered")
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData,
            "refuse an invalid {field} without attaching media"
        );
    }
    assert!(session.media.is_empty());
}

/// Only a matching busy receipt permits another attempt after the grant is sent.
#[tokio::test]
async fn recovery_retries_busy_but_never_replays_a_rejected_or_uncertain_registration() {
    use tokio::net::UnixListener as Listener;

    async fn register(listener: &Listener, uid: u32, state: Option<&str>) -> Value {
        let (socket, _) = listener.accept().await.unwrap();
        let mut peer = Channel::<LIMIT>::negotiate(socket, uid).await.unwrap();
        let worker = Uuid::new_v4().to_string();
        peer.send(&json!({"worker":worker})).await.unwrap();
        let request = peer.receive().await.unwrap();
        assert_eq!(request["op"], "register_bidirectional");
        let grant = request["grant"].clone();
        assert_eq!(grant["worker"], worker);
        if let Some(state) = state {
            peer.send(&json!({"state":state,"grant":grant}))
                .await
                .unwrap();
        }
        grant
    }

    for response in [None, Some("registration_rejected"), Some("busy")] {
        let (host, listener, path) = host_fixture(Arc::new(|_| panic!("no incoming call")));
        let endpoint = host.endpoint().unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = Listener::from_std(listener).unwrap();
        let station = endpoint.station;
        let uid = endpoint.uid;
        let scenario = async {
            let initial = async {
                let mut old = endpoint.connect(station, Arc::new(row(1))).await.unwrap();
                let receipt = old.register(&endpoint.trial).await.unwrap();
                assert!(matches!(receipt, RegistrationReceipt::Registered));
                old
            };
            let (old, first) = tokio::join!(initial, register(&listener, uid, Some("registered")));
            assert_eq!(old.grant, first);

            let (_owner, requests) = mpsc::channel();
            let stop = AtomicBool::new(false);
            let reconnect = endpoint.recover(station, old, &stop, &requests);
            let replacement = async {
                let grant = register(&listener, uid, response).await;
                assert_ne!(grant["worker"], first["worker"]);
                assert_ne!(grant["request_id"], first["request_id"]);
                assert_eq!(grant["account_id"], first["account_id"]);
                if response == Some("busy") {
                    let next = register(&listener, uid, Some("registered")).await;
                    assert_ne!(next["request_id"], grant["request_id"]);
                    return Some(next);
                }
                None
            };
            let (result, accepted) = tokio::join!(reconnect, replacement);
            match accepted {
                Some(grant) => assert_eq!(result.unwrap().grant, grant),
                None => {
                    let Err(error) = result else {
                        panic!("an unconfirmed route must retire");
                    };
                    if response.is_some() {
                        assert_eq!(error.kind(), ErrorKind::InvalidData);
                    } else {
                        assert!(interrupted(&error));
                    }
                }
            }
        };
        timeout(Duration::from_secs(6), scenario).await.unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[path = "lifecycle_tests.rs"]
mod lifecycle_tests;
#[path = "session_tests.rs"]
mod session_tests;

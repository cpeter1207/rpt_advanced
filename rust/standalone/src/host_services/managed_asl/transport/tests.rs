use super::*;
use crate::host_services::{HostServicesOwner, gateway_tests::account};
use crate::iax::gateway::Gateway;
use rptadv_gateway_pcm::{Grant, Worker, now_ns};
use rptadv_station_ipc::{Channel, service_uid};
use serde_json::json;
use std::{
    ffi::c_void,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use uuid::Uuid;

static INITIAL: AtomicBool = AtomicBool::new(true);
static HANDED_OFF: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static RELEASE: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn authorize(
    _: *const abi::rptadv_asl_identity_v1,
    _: abi::rptadv_peer_bytes_v1,
    _: abi::rptadv_peer_bytes_v1,
    proof: *mut *mut c_void,
) -> i32 {
    if INITIAL.swap(false, Ordering::AcqRel) {
        unsafe { proof.write(std::ptr::dangling_mut::<u8>().cast()) };
        return 0;
    }
    STARTED.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !RELEASE.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    -1
}
unsafe extern "C" fn complete(_: *mut c_void, peer: *mut c_void) -> i32 {
    HANDED_OFF.store(!peer.is_null(), Ordering::Release);
    // The synthetic Product caller releases the admitted wrapper to its owner.
    1
}
fn table() -> abi::rptadv_asl_admission_v1 {
    abi::rptadv_asl_admission_v1 {
        struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
        abi_version: 1,
        authorize: Some(authorize),
        complete: Some(complete),
    }
}

fn prepare(host: &HostServicesOwner, attempt: u64, basis: u64, codecs: &[u8]) -> *mut c_void {
    let span = |bytes: &[u8]| abi::rptadv_peer_bytes_v1 {
        data: bytes.as_ptr(),
        length: bytes.len(),
    };
    let row = abi::rptadv_asl_account_v2 {
        struct_size: size_of::<abi::rptadv_asl_account_v2>() as u32,
        abi_version: 2,
        id: identity(account()),
        jitter_min_ms: 20,
        jitter_initial_ms: 40,
        jitter_max_ms: 100,
        registration_interval_s: 600,
        registration_url: span(b""),
        record_version: [0; 16],
        registration_credential: span(b""),
        admission_changed: 0,
        jitter_authored: 0,
    };
    let order = abi::rptadv_asl_codec_policy_v1 {
        local_node: account().wire.get(),
        remote: span(b""),
        codecs: span(codecs),
    };
    let mut token = std::ptr::null_mut();
    assert_eq!(
        unsafe {
            OPERATIONS.prepare_with_codecs.unwrap()(
                host.descriptor().context,
                basis,
                attempt,
                &row,
                1,
                &table(),
                &order,
                1,
                &mut token,
            )
        },
        0
    );
    token
}

fn phase(host: &HostServicesOwner, token: *mut c_void, stage: u32) -> i32 {
    let time = Instant::now() + Duration::from_secs(5);
    loop {
        let result = unsafe { OPERATIONS.step.unwrap()(host.descriptor().context, token, stage) };
        if result != 1 {
            return result;
        }
        assert!(Instant::now() < time, "phase {stage} blocked");
        std::thread::sleep(Duration::from_millis(2));
    }
}

async fn server(socket: tokio::net::UnixListener, mode: &str) {
    let worker = Uuid::new_v4();
    let (mut c, grant) = open_group(&socket, worker).await;
    let observed = json!({"state":"active","grant":grant,"registration":"off"});
    let mut stages = Vec::new();
    let mut polls = 0;
    loop {
        let frame = c.receive().await.unwrap();
        assert_eq!(frame["grant"], grant);
        let op = &frame["op"];
        if op == "withdraw" {
            assert_eq!(
                stages,
                [
                    "apply", "publish", "finish", "apply", "reverse", "apply", "publish", "reverse"
                ]
            );
            assert!(polls > 0);
            c.send(&json!({"grant":grant,"state":"withdrawn"}))
                .await
                .unwrap();
            break;
        }
        if op == "observe" {
            c.send(&observed).await.unwrap();
            continue;
        }
        if let Some(offer) = op.get("listen") {
            polls += 1;
            assert_eq!(offer["ticket"], 1);
            let mut receipt = json!({"grant":grant,"ticket":1,"sequence":offer["sequence"],"endpoint":offer["endpoint"],"lease":"shared","state":"listening"});
            c.send(&receipt).await.unwrap();
            if polls <= 2 {
                let mut challenge = receipt.clone();
                challenge["state"] = json!("authorize");
                challenge["port_id"] = json!(Uuid::from_bytes(account().station));
                challenge["source"] = json!("127.0.0.1");
                challenge["remote"] = json!("716799");
                c.send(&challenge).await.unwrap();
                challenge["state"] = json!(if polls == 1 { "allow" } else { "deny" });
                assert_eq!(c.receive().await.unwrap(), challenge);
                if polls == 1 {
                    receipt["state"] = json!("answered");
                    receipt["port_id"] = challenge["port_id"].clone();
                    receipt["codec"] = json!("ulaw");
                    receipt["rate"] = json!(8000);
                    receipt["origin_ns"] = json!(now_ns());
                    receipt["events"] = json!("asl-v2");
                    c.send(&receipt).await.unwrap();
                    let grant = Grant {
                        station: serde_json::from_value(grant["station"].clone()).unwrap(),
                        worker,
                        endpoint: serde_json::from_value(offer["endpoint"].clone()).unwrap(),
                        generation: offer["sequence"].as_u64().unwrap(),
                        expires: u64::MAX,
                        rate: 8000,
                        downlink: 0,
                        uplink: 0,
                    };
                    let fd = c.as_ref();
                    let (mut worker, audio) = fd
                        .async_io(tokio::io::Interest::READABLE, || {
                            Worker::accept_offer(fd, grant.clone())
                        })
                        .await
                        .unwrap();
                    let events = worker.events().unwrap();
                    let spans = worker.scheduled_receiver().unwrap();
                    receipt["state"] = json!("attached");
                    c.send(&receipt).await.unwrap();
                    let pump = tokio::spawn(worker.run());
                    tokio::time::timeout(Duration::from_secs(3), async {
                        while !HANDED_OFF.load(Ordering::Acquire) {
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                    })
                    .await
                    .unwrap();
                    drop((audio, events, spans));
                    pump.abort();
                    continue;
                }
            }
            receipt["state"] = json!("refused");
            c.send(&receipt).await.unwrap();
            continue;
        }
        let change = &op["transition"];
        let ticket = change["ticket"].as_u64().unwrap();
        let phase = change["phase"].as_str().unwrap();
        stages.push(phase.to_owned());
        if mode == "lost" {
            return;
        }
        let state = match phase {
            "apply" => {
                assert_eq!(
                    change["rows"][Uuid::from_bytes(account().station).to_string()]["codecs"][""],
                    json!(["ulaw"])
                );
                if ticket == 2 { "refused" } else { "applied" }
            }
            "publish" => "published",
            "finish" => "finished",
            "reverse" => "reversed",
            _ => panic!("unexpected transition"),
        };
        c.send(&json!({"grant":grant,"state":state,"ticket":ticket}))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn supervised_group_drives_the_original_frontend_without_entering_a_native_listener() {
    assert!(select(None).unwrap().is_none());
    assert!(select(Some("1".into())).unwrap().is_some());
    assert!(select(Some("true".into())).is_err());
    for mode in ["lost", "active"] {
        let path = std::env::temp_dir().join(format!("shared-asl-{}", Uuid::new_v4().simple()));
        let socket = tokio::net::UnixListener::bind(&path).unwrap();
        let target = Gateway::test_listener(path.clone());
        let remote = tokio::spawn(server(socket, mode));
        tokio::task::spawn_blocking(move || {
            let mut host = HostServicesOwner::new(None).unwrap();
            let mut access = host.network_access();
            access.asl_listener = Some(target);
            host.context.asl = Some(Frontend::start(access).unwrap());
            let first = prepare(&host, 1, 0, b"ulaw");
            if mode == "lost" {
                assert_eq!(phase(&host, first, 1), -1);
                assert!(host.join_asl());
                return;
            }
            for stage in [1, 2, 4] {
                assert_eq!(phase(&host, first, stage), 0);
            }
            // No ingress yet. Apply and reverse a failed bind, then reverse
            // a second published candidate without changing committed basis.
            let conflict = prepare(&host, 2, 1, b"ulaw");
            assert_eq!(phase(&host, conflict, 1), -1);
            for stage in [3, 4] {
                assert_eq!(phase(&host, conflict, stage), 0);
            }
            let reverse = prepare(&host, 3, 1, b"ulaw");
            for stage in [1, 2, 3, 4] {
                assert_eq!(phase(&host, reverse, stage), 0);
            }
            let large = prepare(&host, 4, 1, &[b'u'; 8192]);
            assert_eq!(phase(&host, large, 1), -1);
            for stage in [3, 4] {
                assert_eq!(phase(&host, large, stage), 0);
            }
            host.open_asl();
            let deadline = Instant::now() + Duration::from_secs(4);
            while !STARTED.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!host.asl_quiescent());
            RELEASE.store(true, Ordering::Release);
            while !host.asl_quiescent() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(host.join_asl());
        })
        .await
        .unwrap();
        remote.await.unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn pending_selections_drain_prior_callbacks_before_replacing_a_listener() {
    let host = HostServicesOwner::new(None).unwrap();
    let shared = Arc::new(Shared {
        state: Mutex::new(State::default()),
        wake: Condvar::new(),
        network: host.network_access(),
    });
    assert!(!peers::eligible(&shared, account()));
    shared.lock().ingress = true;
    assert!(peers::reserve_turn(&shared, &Arc::new(())).is_none());
    shared.lock().shutdown = true;
    assert!(peers::reserve_turn(&shared, &Arc::new(())).is_none());
    assert!(!peers::eligible(&shared, account()));
    let job = {
        let mut state = shared.lock();
        state.shutdown = false;
        let job =
            Arc::new(unsafe { state.selection(0, 1, &[], CodecOrders::new(), table()) }.unwrap());
        state.pending = Some(Pending {
            selection: job.clone(),
            queued: None,
            running: true,
            reply: None,
        });
        job
    };
    assert!(peers::reserve_turn(&shared, &Arc::new(())).is_none());
    assert!(!peers::eligible(&shared, account()));
    shared.lock().polling = true;
    assert!(peers::reserve_turn(&shared, &Arc::new(())).is_none());
    let mut owner = Owner::default();
    assert_eq!(owner.phase(&shared, &job, 1), Ok(false));
    assert!(!owner.materialized);
    shared.lock().polling = false;
    assert_eq!(owner.phase(&shared, &job, 1), Ok(true));
}

async fn open_group(
    socket: &tokio::net::UnixListener,
    worker: Uuid,
) -> (Channel<8192>, serde_json::Value) {
    let stream = socket.accept().await.unwrap().0;
    let mut c = Channel::negotiate(stream, service_uid()).await.unwrap();
    c.send(&json!({"worker":worker})).await.unwrap();
    let request = c.receive().await.unwrap();
    assert_eq!(request["op"], "prepare_group");
    let grant = request["grant"].clone();
    assert_eq!(request, json!({"op":"prepare_group","grant":grant}));
    c.send(&json!({"grant":grant,"state":"prepared"}))
        .await
        .unwrap();
    assert_eq!(
        c.receive().await.unwrap(),
        json!({"grant":grant,"op":"activate"})
    );
    c.send(&json!({"grant":grant,"state":"active","registration":"off"}))
        .await
        .unwrap();
    (c, grant)
}

async fn stage(
    c: &mut Channel<8192>,
    grant: &serde_json::Value,
    phase: &str,
    state: &str,
) -> serde_json::Value {
    let request = c.receive().await.unwrap();
    assert_eq!(request["grant"], *grant);
    let update = request["op"]["transition"].clone();
    assert_eq!(update["phase"], phase);
    assert_eq!(update["ticket"], 1);
    if state != "lost" {
        c.send(&json!({"grant":grant,"ticket":1,"state":state}))
            .await
            .unwrap();
    }
    update
}

async fn restore_session(socket: tokio::net::UnixListener, mode: &str, ready: Arc<AtomicBool>) {
    let first = Uuid::new_v4();
    let (mut c, grant) = open_group(&socket, first).await;
    let rows = stage(&mut c, &grant, "apply", "applied").await;
    stage(&mut c, &grant, "publish", "published").await;
    stage(&mut c, &grant, "finish", "finished").await;
    let poll = c.receive().await.unwrap();
    assert!(poll["op"]["listen"].is_object());
    drop(c);
    if mode == "closed" {
        ready.store(true, Ordering::Release);
        return;
    }
    if mode == "busy" {
        let (mut c, grant) = open_group(&socket, Uuid::new_v4()).await;
        assert_eq!(stage(&mut c, &grant, "apply", "refused").await, rows);
        stage(&mut c, &grant, "reverse", "reversed").await;
        assert_eq!(
            c.receive().await.unwrap(),
            json!({"grant":grant,"op":"withdraw"})
        );
        c.send(&json!({"grant":grant,"state":"withdrawn"}))
            .await
            .unwrap();
    }
    let (mut next, fresh) = open_group(
        &socket,
        if mode == "same" {
            first
        } else {
            Uuid::new_v4()
        },
    )
    .await;
    assert_ne!(grant["listener_id"], fresh["listener_id"]);
    assert_ne!(grant["request_id"], fresh["request_id"]);
    if mode == "same" {
        assert!(next.receive().await.is_err());
    } else {
        for (phase, state) in [
            ("apply", "applied"),
            ("publish", "published"),
            ("finish", "finished"),
        ] {
            let result = stage(
                &mut next,
                &fresh,
                phase,
                if mode == phase { "lost" } else { state },
            )
            .await;
            if phase == "apply" {
                assert_eq!(result, rows);
            }
            if mode == phase {
                break;
            }
        }
        if mode == "busy" {
            let frame = next.receive().await.unwrap();
            let poll = &frame["op"]["listen"];
            assert_eq!(frame["grant"], fresh);
            assert_eq!(poll["ticket"], 1);
            let mut receipt = json!({"grant":fresh,"ticket":1,"sequence":poll["sequence"],"endpoint":poll["endpoint"],"lease":"shared","state":"listening"});
            next.send(&receipt).await.unwrap();
            ready.store(true, Ordering::Release);
            tokio::time::sleep(Duration::from_millis(40)).await;
            receipt["state"] = json!("refused");
            next.send(&receipt).await.unwrap();
            assert_eq!(
                next.receive().await.unwrap(),
                json!({"grant":fresh,"op":"withdraw"})
            );
            next.send(&json!({"grant":fresh,"state":"withdrawn"}))
                .await
                .unwrap();
            return;
        }
    }
    drop(next);
    assert!(
        tokio::time::timeout(Duration::from_millis(1200), socket.accept())
            .await
            .is_err()
    );
    ready.store(true, Ordering::Release);
}

#[tokio::test]
async fn only_a_fresh_incarnation_can_restore_the_last_committed_listener() {
    for mode in ["busy", "same", "apply", "publish", "finish", "closed"] {
        let path = std::env::temp_dir().join(format!("restore-asl-{}", Uuid::new_v4().simple()));
        let socket = tokio::net::UnixListener::bind(&path).unwrap();
        let target = Gateway::test_listener(path.clone());
        let ready = Arc::new(AtomicBool::new(false));
        let check = ready.clone();
        let server = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(7), restore_session(socket, mode, check))
                .await
                .unwrap()
        });
        tokio::task::spawn_blocking(move || {
            let mut host = HostServicesOwner::new(None).unwrap();
            let mut access = host.network_access();
            access.asl_listener = Some(target);
            host.context.asl = Some(Frontend::start(access).unwrap());
            let token = prepare(&host, 1, 0, b"ulaw");
            for stage in [1, 2, 4] {
                assert_eq!(phase(&host, token, stage), 0);
            }
            host.open_asl();
            let deadline = Instant::now() + Duration::from_secs(8);
            while !ready.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline, "{mode}");
                std::thread::sleep(Duration::from_millis(1));
            }
            while !host.asl_quiescent() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(host.join_asl());
        })
        .await
        .unwrap();
        server.await.unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

async fn interrupted(mode: &str) {
    let host = HostServicesOwner::new(None).unwrap();
    let mut state = State {
        callbacks: Some(table()),
        committed: Some(NonZeroU64::MIN),
        ingress: true,
        ..State::default()
    };
    let job = Arc::new(unsafe { state.selection(1, 2, &[], CodecOrders::new(), table()) }.unwrap());
    let shared = Shared {
        state: Mutex::new(state),
        wake: Condvar::new(),
        network: host.network_access(),
    };
    let path = std::env::temp_dir().join(format!("stale-asl-{}", Uuid::new_v4().simple()));
    let target = Gateway::test_listener(path.clone());
    let owners = Arc::new(());
    let held = (mode == "held").then(|| owners.clone());
    shared.lock().polling = mode == "polling";
    let stale = Uuid::new_v4();
    let mut budget = Activations::default();
    assert!(
        matches!(recover(&shared,&target,&owners,stale,io::ErrorKind::InvalidData,&mut budget).await,Err(e) if e.kind()==io::ErrorKind::InvalidData)
    );
    let restore = recover(
        &shared,
        &target,
        &owners,
        stale,
        io::ErrorKind::UnexpectedEof,
        &mut budget,
    );
    let change = async {
        if mode == "malformed" {
            let listener = tokio::net::UnixListener::bind(&path).unwrap();
            let stream = listener.accept().await.unwrap().0;
            let mut c = Channel::<8192>::negotiate(stream, service_uid())
                .await
                .unwrap();
            c.send(&json!({"worker":Uuid::nil()})).await.unwrap();
            return;
        }
        let guard = matches!(mode, "held" | "polling");
        let listener = guard.then(|| tokio::net::UnixListener::bind(&path).unwrap());
        if let Some(listener) = listener {
            assert!(
                tokio::time::timeout(Duration::from_millis(1200), listener.accept())
                    .await
                    .is_err()
            );
        } else {
            let delay = if mode == "offline" { 1200 } else { 10 };
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let mut state = shared.lock();
        match mode {
            "stop" | "offline" | "polling" | "held" => state.shutdown = true,
            "closed" => state.ingress = false,
            "pending" => {
                state.pending = Some(Pending {
                    selection: job,
                    queued: None,
                    running: false,
                    reply: None,
                })
            }
            "basis" => state.committed = NonZeroU64::new(2),
            "callbacks" => state.callbacks = None,
            _ => unreachable!(),
        }
        drop(held);
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(biased;restore,change)
    })
    .await
    .unwrap();
    let expected = if mode == "malformed" {
        io::ErrorKind::InvalidData
    } else {
        io::ErrorKind::Interrupted
    };
    assert!(matches!(result,Err(e) if e.kind()==expected), "{mode}");
    if path.exists() {
        std::fs::remove_file(path).unwrap();
    }
}

#[tokio::test]
async fn restoration_requires_a_stable_owner_and_retirement_of_every_old_proof_and_wrapper() {
    tokio::join!(
        interrupted("stop"),
        interrupted("closed"),
        interrupted("pending"),
        interrupted("basis"),
        interrupted("callbacks"),
        interrupted("held"),
        interrupted("polling"),
        interrupted("offline"),
        interrupted("malformed")
    );
}

#[test]
fn station_reconnect_budget_includes_initial_activation_and_all_new_attempts() {
    let start = tokio::time::Instant::now();
    let mut budget = Activations::default();
    for second in 0..5 {
        let now = start + Duration::from_secs(second);
        assert_eq!(budget.earliest(now), now);
        budget.record(now);
    }
    assert_eq!(
        budget.earliest(start + Duration::from_secs(10)),
        start + Duration::from_secs(61)
    );
    budget.record(start + Duration::from_secs(61));
    assert_eq!(
        budget.earliest(start + Duration::from_secs(61)),
        start + Duration::from_secs(62)
    );
    assert_eq!(
        budget.earliest(start + Duration::from_secs(80)),
        start + Duration::from_secs(80)
    );
}

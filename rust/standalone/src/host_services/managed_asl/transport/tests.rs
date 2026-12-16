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
    let endpoint = socket.accept().await.unwrap().0;
    let mut c = Channel::<8192>::negotiate(endpoint, service_uid())
        .await
        .unwrap();
    let worker = Uuid::new_v4();
    c.send(&json!({"worker":worker})).await.unwrap();
    let prepare = c.receive().await.unwrap();
    assert_eq!(prepare["op"], "prepare_group");
    let grant = prepare["grant"].clone();
    c.send(&json!({"state":"prepared","grant":grant}))
        .await
        .unwrap();
    assert_eq!(
        c.receive().await.unwrap(),
        json!({"op":"activate","grant":grant})
    );
    let observed = json!({"state":"active","grant":grant,"registration":"off"});
    c.send(&observed).await.unwrap();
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
    assert!(peers::reserve_turn(&shared).is_none());
    shared.lock().shutdown = true;
    assert!(peers::reserve_turn(&shared).is_none());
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
    assert!(peers::reserve_turn(&shared).is_none());
    assert!(!peers::eligible(&shared, account()));
    shared.lock().polling = true;
    assert!(peers::reserve_turn(&shared).is_none());
    let mut owner = Owner::default();
    assert_eq!(owner.phase(&shared, &job, 1), Ok(false));
    assert!(!owner.materialized);
    shared.lock().polling = false;
    assert_eq!(owner.phase(&shared, &job, 1), Ok(true));
}

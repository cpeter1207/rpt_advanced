use super::*;
use crate::host_services::{
    HostServicesOwner,
    gateway_tests::{account, caller, fixture},
    managed_asl::{Delays, Frontend, PeerCodecOrders, Row, Rows, Shared, State},
};
use crate::iax::playout::Receiver;
use std::{
    collections::BTreeSet,
    ffi::c_void,
    ptr,
    sync::{
        Condvar, Mutex,
        atomic::{AtomicPtr, Ordering},
    },
};

#[tokio::test]
async fn registered_gateway_honors_the_playout_fence_until_final_peer_release() {
    static CALL: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
    unsafe extern "C" fn authorize(
        _: *const abi::rptadv_asl_identity_v1,
        _: abi::rptadv_peer_bytes_v1,
        _: abi::rptadv_peer_bytes_v1,
        out: *mut *mut c_void,
    ) -> i32 {
        unsafe {
            out.write(ptr::dangling_mut::<u8>().cast());
        }
        0
    }
    unsafe extern "C" fn complete(_: *mut c_void, peer: *mut c_void) -> i32 {
        CALL.store(peer, Ordering::Release);
        0
    }
    unsafe extern "C" fn step(_: *mut c_void) -> i32 {
        0
    }
    let mut host = HostServicesOwner::new(None).unwrap();
    assert!(unsafe { GatewayAdmission::managed(&host) }.is_none());
    let table = abi::rptadv_asl_admission_v1 {
        struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
        abi_version: 1,
        authorize: Some(authorize),
        complete: Some(complete),
    };
    let local = account();
    let (shared, selected) = selection(&mut host, Some(table));
    let mut bridge = unsafe { GatewayAdmission::managed(&host) }.unwrap();
    let descriptor = host.descriptor();
    let ctx = descriptor.context;
    for mode in [
        "wrong-codec",
        "wrong-tuple",
        "withdrawn",
        "attached",
        "fenced",
    ] {
        let mut f = fixture();
        let (owner, control) = Receiver::pair();
        f.route.playout = Some(control);
        f.route.jitter_ms = [20, 40, 100];
        match mode {
            "wrong-codec" => f.route.codec = "not-selected".to_owned(),
            "wrong-tuple" => f.route.jitter_ms = [20, 70, 100],
            "withdrawn" => shared.lock().ingress = false,
            _ => {}
        }
        let offer = bridge.reserve(local, caller()).await.unwrap();
        let lease = Arc::new(());
        assert!(offer.send((f.route, Arc::downgrade(&lease))).is_ok());
        bridge.drain().await.unwrap();
        let peer = CALL.swap(ptr::null_mut(), Ordering::Acquire);
        shared.lock().ingress = true;
        if !matches!(mode, "attached" | "fenced") {
            assert!(peer.is_null());
            continue;
        }
        assert!(!peer.is_null());
        let mut token = ptr::null_mut();
        if mode == "fenced" {
            shared.lock().peers.fence(&BTreeSet::from([local.station]));
        }
        let result = unsafe {
            descriptor.peer_step_attach.unwrap()(ctx, peer, Some(step), ptr::null_mut(), &mut token)
        };
        if mode == "fenced" {
            assert_eq!(result, -1);
            assert!(token.is_null());
        } else {
            assert_eq!(result, 0);
            let mut next = selected.clone();
            next.get_mut(&local.station).unwrap().delays = Delays::new(30, 50, 120).unwrap();
            shared.lock().peers.fence(&BTreeSet::from([local.station]));
            for (rows, reversing, expected) in [
                (&next, false, [30, 50, 120]),
                (&selected, true, [20, 40, 100]),
            ] {
                assert_eq!(shared.lock().peers.adjust(rows, reversing), Ok(false));
                let command = tokio::time::timeout(Duration::from_secs(1), owner.next())
                    .await
                    .unwrap();
                assert_eq!(command.tuple(), expected);
                assert_eq!(shared.lock().peers.adjust(rows, reversing), Ok(false));
                command.complete(true);
                assert_eq!(shared.lock().peers.adjust(rows, reversing), Ok(true));
            }
            unsafe {
                descriptor.peer_step_stop.unwrap()(ctx, token);
                descriptor.peer_step_detach.unwrap()(ctx, token);
            }
            assert!(!shared.lock().peers.drained(&selected));
        }
        unsafe {
            descriptor.peer_destroy.unwrap()(ctx, peer);
        }
        assert!(shared.lock().peers.drained(&selected));
        shared.lock().peers.released();
    }
}

fn selection(
    host: &mut HostServicesOwner,
    table: Option<abi::rptadv_asl_admission_v1>,
) -> (Arc<Shared>, Rows) {
    let local = account();
    let row = Row {
        authority: local,
        delays: Delays::new(20, 40, 100).unwrap(),
        codecs: PeerCodecOrders::from([(String::new(), Arc::from(["ulaw".to_owned()]))]),
        registration: None,
        worker: None,
    };
    let selected = Rows::from([(local.station, row)]);
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            published: selected.clone(),
            callbacks: table,
            ingress: true,
            ..State::default()
        }),
        wake: Condvar::new(),
        network: host.network_access(),
    });
    host.context.asl = Some(Frontend {
        shared: shared.clone(),
        thread: None,
    });
    (shared, selected)
}

#[test]
fn outgoing_calls_recheck_the_native_owner_and_join_without_a_second_attempt() {
    use crate::iax::gateway::{Gateway, Outbound};
    use rptadv_gateway_pcm::{Grant, Worker};
    use rptadv_station_ipc::{Channel, service_uid};
    use serde_json::json;
    use std::{io::ErrorKind, os::unix::net::UnixListener, thread, time::Instant};
    use uuid::Uuid;
    struct Checks {
        owner: thread::ThreadId,
        remaining: u32,
        replace: Option<Arc<Shared>>,
    }
    unsafe extern "C" fn current(raw: *mut c_void) -> u32 {
        let state = unsafe { &mut *raw.cast::<Checks>() };
        if state.owner != thread::current().id() || state.remaining == 0 {
            return 0;
        }
        state.remaining -= 1;
        if state.remaining == 3
            && let Some(shared) = &state.replace
        {
            shared
                .lock()
                .published
                .get_mut(&account().station)
                .unwrap()
                .codecs
                .clear();
        }
        1
    }
    assert!(Outbound::select(None).unwrap().is_none());
    assert!(Outbound::select(Some("1".into())).unwrap().is_some());
    assert!(Outbound::select(Some("wrong".into())).is_err());
    for mode in [
        "refused", "revoked", "lost", "success", "final", "stop", "policy", "missing",
    ] {
        let path = std::env::temp_dir().join(format!("outbound-{}", Uuid::new_v4().simple()));
        let server = UnixListener::bind(&path).unwrap();
        server.set_nonblocking(true).unwrap();
        let mut host = HostServicesOwner::new(None).unwrap();
        let (shared, _) = selection(&mut host, None);
        host.context.asl_dial = Some(Outbound::new(Gateway::test_dial(path.clone())));
        let endpoint = "127.0.0.1:24568";
        if mode == "missing" {
            shared
                .lock()
                .published
                .get_mut(&account().station)
                .unwrap()
                .codecs
                .clear();
        }
        let peer = thread::spawn(move || {
            if mode == "missing" {
                return;
            }
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let stream = tokio::net::UnixListener::from_std(server)
                        .unwrap()
                        .accept()
                        .await
                        .unwrap()
                        .0;
                    let mut c = Channel::<8192>::negotiate(stream, service_uid())
                        .await
                        .unwrap();
                    let worker = Uuid::new_v4();
                    c.send(&json!({"worker":worker,"role":"dial"}))
                        .await
                        .unwrap();
                    let selection = c.receive().await.unwrap();
                    assert_eq!(selection["op"], "prepare_dial");
                    assert_eq!(
                        selection["account"],
                        json!({"node":716701,"port":4569,"codecs":["ulaw"]})
                    );
                    let grant = &selection["grant"];
                    c.send(&json!({"state":"prepared","grant":grant}))
                        .await
                        .unwrap();
                    assert_eq!(
                        c.receive().await.unwrap(),
                        json!({"op":"activate","grant":grant})
                    );
                    c.send(&json!({"state":"active","grant":grant,"registration":"off"}))
                        .await
                        .unwrap();
                    let Ok(body) = c.receive().await else {
                        assert_eq!(mode, "revoked");
                        return;
                    };
                    let dial = &body["op"]["dial"];
                    assert_eq!(dial["destination"], "716799");
                    assert_eq!(dial["address"], endpoint);
                    assert_eq!(dial["jitter_ms"], json!([20, 40, 100]));
                    assert_eq!(dial["lease"], "supervised");
                    assert_eq!(dial["events"], "asl-v2");
                    let id = dial["endpoint"].clone();
                    let mut receipt =
                        json!({"grant":grant,"state":"refused","sequence":1,"endpoint":id});
                    if mode == "lost" {
                        return;
                    }
                    let mut pump = None;
                    if mode == "refused" {
                        c.send(&receipt).await.unwrap();
                    } else {
                        receipt["state"] = json!("answered");
                        receipt["codec"] = json!("ulaw");
                        receipt["rate"] = json!(8000);
                        receipt["lease"] = json!("supervised");
                        receipt["events"] = json!("asl-v2");
                        receipt["origin_ns"] = json!(rptadv_gateway_pcm::now_ns());
                        c.send(&receipt).await.unwrap();
                        let offer = Grant {
                            station: serde_json::from_value(grant["station"].clone()).unwrap(),
                            worker,
                            endpoint: serde_json::from_value(id).unwrap(),
                            generation: 1,
                            rate: 8000,
                            expires: u64::MAX,
                            uplink: 0,
                            downlink: 0,
                        };
                        let socket = c.as_ref();
                        let (transport, audio) = socket
                            .async_io(tokio::io::Interest::READABLE, || {
                                Worker::accept_offer(socket, offer.clone())
                            })
                            .await
                            .unwrap();
                        receipt["state"] = json!("attached");
                        c.send(&receipt).await.unwrap();
                        pump = Some((tokio::spawn(transport.run()), audio));
                    }
                    loop {
                        match c.receive().await {
                            Ok(command) if command["op"] == "observe" => c
                                .send(&json!({"grant":grant,"state":"active","registration":"off"}))
                                .await
                                .unwrap(),
                            Ok(command) => {
                                assert_eq!(command["op"], "withdraw");
                                let _ = c.send(&json!({"grant":grant,"state":"withdrawn"})).await;
                                break;
                            }
                            Err(error) => {
                                assert_ne!(error.kind(), ErrorKind::TimedOut);
                                break;
                            }
                        }
                    }
                    drop(pump);
                });
        });
        let mut checks = Checks {
            owner: thread::current().id(),
            replace: (mode == "policy").then(|| shared.clone()),
            remaining: match mode {
                "revoked" => 1,
                "final" => 4,
                _ => 8,
            },
        };
        let mut raw = ptr::null_mut();
        let status = unsafe {
            super::super::originate(
                host.descriptor().context,
                &super::super::identity(account()),
                super::super::span("716799"),
                super::super::span(endpoint),
                4096,
                Some(current),
                ptr::from_mut(&mut checks).cast(),
                &mut raw,
            )
        };
        if matches!(mode, "success" | "stop") {
            assert_eq!(status, 0);
            assert!(!raw.is_null());
            assert_eq!(checks.remaining, 3);
            if mode == "stop" {
                let _ = host.join_asl();
            }
            unsafe {
                host.descriptor().peer_destroy.unwrap()(host.descriptor().context, raw);
            }
            if mode == "success" {
                peer.join().unwrap();
                std::fs::remove_file(path).unwrap();
                continue;
            }
        } else {
            assert_eq!(status, -1);
            assert!(raw.is_null());
        }
        let end = Instant::now() + Duration::from_secs(3);
        while !host.join_asl() {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
        assert!(shared.lock().peers.drained(&Rows::default()));
        peer.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn managed_dial_selection_never_silently_enables_the_native_path() {
    const KEY: &str = "RPT_ADVANCED_ASL_DIAL_GATEWAY";
    const CHILD: &str = "RPT_ADVANCED_ASL_DIAL_TEST";
    if let Some(role) = std::env::var_os(CHILD) {
        let mut host = HostServicesOwner::new(None).unwrap();
        let result = host.install_asl();
        if role == "1" {
            assert!(result.is_ok());
            assert!(host.context.asl_dial.is_some());
            assert!(host.join_asl());
        } else {
            assert_eq!(result, Err(crate::runtime::RuntimeError::Start));
            assert!(host.context.asl.is_none());
        }
        return;
    }
    for mode in ["1", "invalid"] {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(
                concat!(
                    module_path!(),
                    "::managed_dial_selection_never_silently_enables_the_native_path"
                )
                .split_once("::")
                .unwrap()
                .1,
            )
            .env(KEY, mode)
            .env(CHILD, mode)
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn asynchronous_finish_holds_the_fence_without_blocking_station_state() {
    use crate::host_services::managed_asl::peers::{Attachment, Entry};
    use crate::host_services::managed_asl::{CodecOrders, Owner, Pending};
    use std::num::NonZeroU64;
    unsafe extern "C" fn authorize(
        _: *const abi::rptadv_asl_identity_v1,
        _: abi::rptadv_peer_bytes_v1,
        _: abi::rptadv_peer_bytes_v1,
        _: *mut *mut c_void,
    ) -> i32 {
        -1
    }
    unsafe extern "C" fn authorize2(
        _: *const abi::rptadv_asl_identity_v1,
        _: abi::rptadv_peer_bytes_v1,
        _: abi::rptadv_peer_bytes_v1,
        _: *mut *mut c_void,
    ) -> i32 {
        -2
    }
    unsafe extern "C" fn complete(_: *mut c_void, _: *mut c_void) -> i32 {
        0
    }
    unsafe extern "C" fn complete2(_: *mut c_void, _: *mut c_void) -> i32 {
        1
    }
    let table = abi::rptadv_asl_admission_v1 {
        struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
        abi_version: 1,
        authorize: Some(authorize),
        complete: Some(complete),
    };
    let old = abi::rptadv_asl_admission_v1 {
        complete: Some(complete2),
        ..table
    };
    let host = HostServicesOwner::new(None).unwrap();
    let local = account();
    for mode in [
        "incumbent",
        "pending",
        "late",
        "lost",
        "closed",
        "stop",
        "basis",
        "replacement",
        "authorize",
        "complete",
        "unchanged",
        "release",
        "retired",
        "reverse",
    ] {
        let mut state = State {
            callbacks: Some(old),
            ingress: mode != "unchanged",
            ..State::default()
        };
        let job =
            Arc::new(unsafe { state.selection(0, 1, &[], CodecOrders::new(), table) }.unwrap());
        state.callbacks = Some(table);
        state.pending = Some(Pending {
            selection: job.clone(),
            queued: None,
            running: true,
            reply: None,
        });
        let (_owner, control) = Receiver::pair();
        let mut entry = Some(Entry {
            authority: local,
            delays: Delays::new(20, 40, 100).unwrap(),
            phase: Attachment::Retiring,
            control,
            queued: None,
        });
        state.peers.fence(&BTreeSet::from([local.station]));
        if mode == "pending" {
            state
                .peers
                .entries
                .insert(NonZeroU64::MIN, entry.take().unwrap());
        }
        if mode == "incumbent" {
            state.committed = Some(NonZeroU64::MIN);
        }
        let shared = Shared {
            state: Mutex::new(state),
            wake: Condvar::new(),
            network: host.network_access(),
        };
        if mode == "reverse" {
            let mut owner = Owner::default();
            let shared = Arc::new(shared);
            assert_eq!(owner.phase(&shared, &job, 3), Ok(true));
            assert!(shared.lock().matches_callbacks(old));
            continue;
        }
        let result = shared.finalize(&job, || {
            let mut state = shared
                .state
                .try_lock()
                .expect("listener I/O must leave the station responsive");
            assert!(state.peers.fenced.contains(&local.station));
            match mode {
                "late" => {
                    state
                        .peers
                        .entries
                        .insert(NonZeroU64::MIN, entry.take().unwrap());
                }
                "lost" => return Err(()),
                "closed" => state.ingress = false,
                "stop" => state.shutdown = true,
                "basis" => state.committed = Some(NonZeroU64::MIN),
                "replacement" => state.pending = None,
                "authorize" => state.callbacks.as_mut().unwrap().authorize = Some(authorize2),
                "complete" => state.callbacks = Some(old),
                "retired" => state.callbacks = None,
                "unchanged" | "release" => {}
                _ => panic!("unexpected listener effect for {mode}"),
            }
            Ok(())
        });
        let expected = match mode {
            "pending" => Ok(false),
            "release" | "unchanged" => Ok(true),
            _ => Err(()),
        };
        assert_eq!(result, expected, "{mode}");
        assert!(shared.lock().peers.fenced.contains(&local.station));
    }
}

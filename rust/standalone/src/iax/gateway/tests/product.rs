use super::*;
use crate::{abi, host_services::GatewayAdmission};
use rptadv_gateway_pcm::{Grant, Worker, now_ns};
use std::{
    ffi::c_void,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    thread,
};

static CALLS: AtomicUsize = AtomicUsize::new(0);
static CANCELLED: AtomicUsize = AtomicUsize::new(0);
static CONSUMED: AtomicUsize = AtomicUsize::new(0);
static RELEASED: AtomicUsize = AtomicUsize::new(0);
static SUSPEND_CONSTRUCTION: AtomicBool = AtomicBool::new(false);
static REVOKED: AtomicBool = AtomicBool::new(false);
static STALLED: AtomicBool = AtomicBool::new(false);
static REJECT: AtomicBool = AtomicBool::new(false);
static DECLINE: AtomicBool = AtomicBool::new(false);

struct Handle(Route);
impl Drop for Handle {
    fn drop(&mut self) {
        RELEASED.fetch_add(1, SeqCst);
    }
}

unsafe extern "C" fn authorize(
    local: *const abi::rptadv_asl_identity_v1,
    remote: abi::rptadv_peer_bytes_v1,
    source: abi::rptadv_peer_bytes_v1,
    out: *mut *mut c_void,
) -> i32 {
    let local = unsafe { &*local };
    let remote = unsafe { std::slice::from_raw_parts(remote.data, remote.length) };
    let source = unsafe { std::slice::from_raw_parts(source.data, source.length) };
    CALLS.fetch_add(1, SeqCst);
    if local.station_uuid != [1; 16]
        || local.account_uuid != [2; 16]
        || local.generation != 52
        || local.wire != 716701
        || local.udp_port != 4569
        || source != b"127.0.0.1"
    {
        return -1;
    }
    let thread = thread::current().id();
    unsafe {
        *out = Box::into_raw(Box::new(thread)).cast();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while STALLED.load(SeqCst) && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    if remote == b"716799" { 0 } else { -1 }
}
unsafe extern "C" fn complete(proof: *mut c_void, peer: *mut c_void) -> i32 {
    let owner = unsafe { Box::from_raw(proof.cast::<thread::ThreadId>()) };
    if *owner != thread::current().id() {
        return 1;
    }
    if peer.is_null() {
        CANCELLED.fetch_add(1, SeqCst);
        return 0;
    }
    let handle = unsafe { &*peer.cast::<Handle>() };
    if REJECT.load(SeqCst) || !handle.0.audio.active(now_ns()) || handle.0.generation != 1 {
        return 1;
    }
    CONSUMED.fetch_add(1, SeqCst);
    unsafe {
        drop(Box::from_raw(peer.cast::<Handle>()));
    }
    0
}
fn table() -> abi::rptadv_asl_admission_v1 {
    abi::rptadv_asl_admission_v1 {
        struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
        abi_version: 1,
        authorize: Some(authorize),
        complete: Some(complete),
    }
}

async fn proof_peer(socket: Socket, station: Uuid, expires: u64, mode: &'static str) {
    let (mut control, grant) = socket.request(station, false).await;
    control
        .send(&json!({"grant":grant,"state":"prepared"}))
        .await
        .unwrap();
    command(&mut control, "activate", &grant).await;
    control
        .send(&json!({"grant":grant,"state":"active","registration":"off"}))
        .await
        .unwrap();
    let pending = control.receive().await.unwrap();
    let endpoint: Uuid =
        serde_json::from_value(pending["op"]["listen"]["endpoint"].clone()).unwrap();
    let mut answer = json!({"grant":grant,"endpoint":endpoint,"sequence":1,"state":"listening"});
    let shared = matches!(mode, "shared" | "shared-stale");
    if shared {
        assert_eq!(pending["op"]["listen"]["lease"], "shared");
        answer["lease"] = json!("shared");
    }
    control.send(&answer).await.unwrap();
    let remote = if mode == "denied" { "716798" } else { "716799" };
    let mut request = json!({"grant":grant,"endpoint":endpoint,"sequence":1,"state":"authorize","remote":remote,"source":"127.0.0.1"});
    if shared {
        request["lease"] = json!("shared");
    }
    control.send(&request).await.unwrap();
    if mode == "stalled" {
        assert!(control.receive().await.is_err());
        return;
    }
    request["state"] = json!(
        if matches!(mode, "denied" | "busy" | "stale" | "shared-stale") {
            "deny"
        } else {
            "allow"
        }
    );
    assert_eq!(control.receive().await.unwrap(), request);
    if matches!(
        mode,
        "denied" | "busy" | "stale" | "shared-stale" | "refused"
    ) {
        answer["state"] = json!("refused");
        control.send(&answer).await.unwrap();
    } else {
        answer["state"] = json!("answered");
        answer["codec"] = json!("ulaw");
        answer["rate"] = json!(8000);
        if shared {
            answer["events"] = json!("asl-v2");
            answer["origin_ns"] = json!(now_ns());
        }
        control.send(&answer).await.unwrap();
        let attachment = Grant {
            station,
            worker: serde_json::from_value(grant["worker"].clone()).unwrap(),
            endpoint,
            generation: 1,
            expires: if shared { u64::MAX } else { expires },
            rate: 8000,
            uplink: 0,
            downlink: 0,
        };
        let socket = control.as_ref();
        let (mut transport, _audio) = socket
            .async_io(tokio::io::Interest::READABLE, || {
                Worker::accept_offer(socket, attachment.clone())
            })
            .await
            .unwrap();
        let _events = shared.then(|| transport.events().unwrap());
        let _spans = shared.then(|| transport.scheduled_receiver().unwrap());
        answer["state"] = json!("attached");
        control.send(&answer).await.unwrap();
        let pump = tokio::spawn(transport.run());
        command(&mut control, "observe", &grant).await;
        control
            .send(&json!({"grant":grant,"state":"active","registration":"off"}))
            .await
            .unwrap();
        let _ = pump.await.unwrap();
    }
    command(&mut control, "withdraw", &grant).await;
    control
        .send(&json!({"grant":grant,"state":"withdrawn"}))
        .await
        .unwrap();
}

async fn run(bridge: &mut GatewayAdmission, mode: &'static str) {
    let (socket, owner) = fixture();
    let expires = now_ns() + 8_000_000_000;
    let worker = tokio::spawn(proof_peer(socket, owner.station, expires, mode));
    let active = select(owner, false)
        .await
        .unwrap()
        .activate()
        .await
        .unwrap();
    SUSPEND_CONSTRUCTION.store(mode == "revoked", SeqCst);
    REVOKED.store(false, SeqCst);
    REJECT.store(mode == "reject", SeqCst);
    DECLINE.store(mode == "decline", SeqCst);
    if matches!(mode, "shared" | "shared-stale") {
        let mut listener = bridge
            .poll(
                active.shared().unwrap(),
                [20, 40, 100],
                expires,
                move |local| {
                    assert_eq!(local, selected(4569));
                    mode == "shared"
                },
            )
            .await
            .unwrap();
        bridge.drain().await.unwrap();
        if mode == "shared" {
            listener = listener.observe().await.unwrap();
        }
        listener.withdraw().await.unwrap();
        worker.await.unwrap();
        return;
    }
    let polls = std::cell::Cell::new(0usize);
    let result = bridge
        .listen(active, [20, 40, 100], expires, |local| {
            assert_eq!(local, selected(4569));
            polls.set(polls.get() + 1);
            mode != "stale" && !(mode == "cancel" && polls.get() >= 5) && !REVOKED.load(SeqCst)
        })
        .await;
    if mode == "stalled" {
        assert_eq!(result.err().unwrap().kind(), std::io::ErrorKind::TimedOut);
    } else {
        result.unwrap().withdraw().await.unwrap();
    }
    worker.await.unwrap();
}

#[tokio::test]
async fn only_the_confirmed_live_route_consumes_the_station_proof() {
    let owner = thread::current().id();
    let factory = move |local: Authority, caller: &Caller, route: Route| {
        assert_ne!(thread::current().id(), owner);
        assert_eq!(local, selected(4569));
        assert_eq!(caller.remote, "716799");
        assert_eq!(caller.source.to_string(), "127.0.0.1");
        assert_eq!((route.codec.as_str(), route.rate), ("ulaw", 8000));
        if SUSPEND_CONSTRUCTION.load(SeqCst) {
            REVOKED.store(true, SeqCst);
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while route.audio.active(now_ns()) {
                assert!(std::time::Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
        }
        (!DECLINE.load(SeqCst)).then(|| Box::new(Handle(route)))
    };
    assert!(unsafe { GatewayAdmission::new(std::ptr::null(), factory) }.is_none());
    let mut bridge = unsafe { GatewayAdmission::new(&table(), factory) }.unwrap();
    for mode in [
        "stale", "denied", "refused", "cancel", "decline", "reject", "admitted", "revoked",
    ] {
        run(&mut bridge, mode).await;
        bridge.drain().await.unwrap();
    }
    assert_eq!(CALLS.load(SeqCst), 7);
    assert_eq!(CANCELLED.load(SeqCst), 5);
    assert_eq!(CONSUMED.load(SeqCst), 1);
    assert_eq!(RELEASED.load(SeqCst), 3);
    STALLED.store(true, SeqCst);
    run(&mut bridge, "stalled").await;
    run(&mut bridge, "busy").await;
    STALLED.store(false, SeqCst);
    bridge.drain().await.unwrap();
    assert_eq!(CALLS.load(SeqCst), 8);
    assert_eq!(CANCELLED.load(SeqCst), 6);
    assert_eq!(CONSUMED.load(SeqCst), 1);
    run(&mut bridge, "shared-stale").await;
    run(&mut bridge, "shared").await;
    assert_eq!(CALLS.load(SeqCst), 9);
    assert_eq!(CANCELLED.load(SeqCst), 6);
    assert_eq!(CONSUMED.load(SeqCst), 2);
}

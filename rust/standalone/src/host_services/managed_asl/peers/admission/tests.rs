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
            callbacks: Some(table),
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

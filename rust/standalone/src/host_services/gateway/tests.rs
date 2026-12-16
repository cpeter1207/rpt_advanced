use super::*;
use crate::iax::{
    gateway::{Caller, Route, Scheduled, Signals},
    managed::Authority,
};
use rptadv_gateway_pcm::{Audio, Event, Events, Grant, Kind, ScheduledReceiver, Worker, now_ns};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use uuid::Uuid;

pub(super) fn account() -> Authority {
    Authority {
        station: [1; 16],
        account: [2; 16],
        generation: 1u64.try_into().unwrap(),
        wire: 716701u64.try_into().unwrap(),
        port: 4569u16.try_into().unwrap(),
    }
}
pub(super) fn caller() -> Caller {
    Caller {
        remote: "716799".into(),
        source: "127.0.0.1".parse().unwrap(),
    }
}
pub(super) struct Fixture {
    pub(super) route: Route,
    owner: Worker,
    remote: Worker,
    audio: Audio,
    events: Events,
    rx: ScheduledReceiver,
}
pub(super) fn fixture() -> Fixture {
    let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
    let expires = now_ns() + 5_000_000_000;
    let endpoint = Uuid::new_v4();
    let grant = Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        endpoint,
        generation: 1,
        downlink: 0,
        uplink: 0,
        expires,
        rate: 8000,
    };
    let offer = grant.offer(&a).unwrap();
    let (mut remote, audio) = Worker::accept_offer(&b, grant).unwrap();
    let (mut owner, station) = offer.confirm().unwrap();
    let signals = Signals::new(owner.events().unwrap());
    let events = remote.events().unwrap();
    let rx = remote.scheduled_receiver().unwrap();
    let sender = owner.scheduled_sender().unwrap();
    let route = Route {
        endpoint,
        generation: 1,
        rate: 8000,
        codec: "ulaw".to_owned(),
        audio: station,
        signals: Some(signals),
        playout: None,
        jitter_ms: [20, 40, 100],
        scheduled: Some(Scheduled {
            sender,
            origin: now_ns(),
            expires,
        }),
    };
    Fixture {
        route,
        owner,
        remote,
        audio,
        events,
        rx,
    }
}

#[test]
fn peer_owner_uses_the_existing_v11_descriptor_and_joins_its_one_callback() {
    let host = HostServicesOwner::new(None).unwrap();
    let descriptor = host.descriptor();
    let ctx = descriptor.context;
    let f = fixture();
    let peer =
        Box::into_raw(gateway::wrap(account(), &caller(), f.route).unwrap()).cast::<c_void>();
    unsafe extern "C" fn step(context: *mut c_void) -> i32 {
        unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::SeqCst);
        0
    }
    let calls = AtomicUsize::new(0);
    let raw = ptr::from_ref(&calls).cast_mut().cast();
    unsafe {
        let mut info: abi::rptadv_peer_info_v1 = std::mem::zeroed();
        info.struct_size = size_of_val(&info) as u32;
        info.abi_version = 1;
        assert_eq!(descriptor.peer_info.unwrap()(ctx, peer, &mut info), 0);
        assert_eq!((info.capabilities, info.protocol), (3, 1));
        assert_eq!(
            std::slice::from_raw_parts(info.remote.data, info.remote.length),
            b"716799"
        );
        assert_eq!(
            std::slice::from_raw_parts(info.local.data, info.local.length),
            b"716701"
        );
        let mut selector = [0; 16];
        assert_eq!(
            managed_asl::OPERATIONS.peer_codec.unwrap()(
                peer,
                selector.as_mut_ptr(),
                selector.len()
            ),
            4
        );
        assert_eq!(&selector[..4], b"ulaw");
        assert_eq!(descriptor.peer_ready.unwrap()(ctx, peer), 1);
        assert_eq!(descriptor.peer_rate.unwrap()(ctx, peer), 8000);
        assert!(descriptor.peer_elapsed_ms.unwrap()(ctx, peer) < 1000);
        assert_eq!(
            descriptor.peer_set_deadline.unwrap()(ctx, peer, 1_000_000),
            0
        );
        let attach = descriptor.peer_step_attach.unwrap();
        let mut token = ptr::null_mut();
        assert_eq!(attach(ctx, peer, Some(step), raw, &mut token), 0);
        let mut duplicate = token;
        assert_eq!(attach(ctx, peer, Some(step), raw, &mut duplicate), -1);
        assert!(duplicate.is_null());
        descriptor.peer_step_wake.unwrap()(ctx, token);
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while calls.load(Ordering::SeqCst) == 0 {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        descriptor.peer_step_stop.unwrap()(ctx, token);
        descriptor.peer_step_detach.unwrap()(ctx, token);
        let stopped = calls.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(calls.load(Ordering::SeqCst), stopped);
        drop(f.owner);
        assert!(descriptor.peer_ready.unwrap()(ctx, peer) < 0);
        assert_eq!(attach(ctx, peer, Some(step), raw, &mut duplicate), -1);
        descriptor.peer_destroy.unwrap()(ctx, peer);
    }
}

#[tokio::test]
async fn scheduled_egress_needs_the_exact_provider_receipt_before_releasing_pcm() {
    let Fixture {
        route,
        owner,
        remote,
        audio: _audio,
        mut events,
        mut rx,
    } = fixture();
    let host = HostServicesOwner::new(None).unwrap();
    let descriptor = host.descriptor();
    let ctx = descriptor.context;
    let peer = Box::into_raw(gateway::wrap(account(), &caller(), route).unwrap()).cast::<c_void>();
    let tx = tokio::spawn(owner.run());
    let back = tokio::spawn(remote.run());
    let mut output = [0; 1984];
    let mut result: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
    result.struct_size = size_of_val(&result) as u32;
    let prepare = |samples: &[f32],
                   out: &mut [u8],
                   flush: u32,
                   result: &mut abi::rptadv_codec_encode_result_v1| unsafe {
        descriptor.peer_prepare_audio.unwrap()(
            ctx,
            peer,
            samples.as_ptr(),
            samples.len(),
            out.as_mut_ptr(),
            out.len(),
            flush,
            result,
        )
    };
    let send = |bytes: &[u8], frames: u32, timestamp: u32| unsafe {
        descriptor.peer_send_prepared.unwrap()(
            ctx,
            peer,
            bytes.as_ptr(),
            bytes.len(),
            frames,
            timestamp,
        )
    };
    assert_eq!(prepare(&[0.1; 160], &mut [], 0, &mut result), 2);
    assert_eq!(result.consumed_frames, 0);
    assert_eq!(prepare(&[0.1; 80], &mut output, 0, &mut result), 1);
    assert_eq!(prepare(&[0.25; 80], &mut output, 0, &mut result), 0);
    assert_eq!(
        (
            result.consumed_frames,
            result.source_frames,
            result.packet_frames
        ),
        (80, 160, 160)
    );
    let bytes = &output[..result.encoded_bytes];
    assert_eq!(send(bytes, 160, 0), 1);
    assert_eq!(send(bytes, 160, 0), 1);
    assert_eq!(send(bytes, 160, 1), -1);
    tokio::time::sleep(Duration::from_millis(12)).await;
    let unit = rx.receive(now_ns()).unwrap();
    assert_eq!(&unit.samples()[..80], [0.1; 80]);
    assert_eq!(&unit.samples()[80..], [0.25; 80]);
    assert_eq!((unit.position, unit.timestamp_ms), (0, 0));
    assert!(unit.reset);
    assert!(rx.receive(now_ns()).is_none());
    let ack = Event {
        kind: Kind::Audio(true),
        token: unit.token,
        expires: unit.expires,
    };
    assert!(events.send(now_ns(), ack));
    tokio::time::sleep(Duration::from_millis(12)).await;
    assert_eq!(send(bytes, 160, 0), 0);
    assert_eq!(send(bytes, 160, 0), -1);
    assert_eq!(send(&[], 0, 20), 1);
    assert_eq!(prepare(&[0.1; 160], &mut output, 0, &mut result), -1);
    tokio::time::sleep(Duration::from_millis(12)).await;
    let end = rx.receive(now_ns()).unwrap();
    assert!(end.samples().is_empty());
    assert_eq!((end.timestamp_ms, end.position), (20, 160));
    assert!(events.send(
        now_ns(),
        Event {
            expires: end.expires,
            token: end.token,
            ..ack
        }
    ));
    tokio::time::sleep(Duration::from_millis(12)).await;
    assert_eq!(send(&[], 0, 20), 0);
    assert_eq!(send(&[], 0, 20), -1);
    assert_eq!(
        unsafe { descriptor.peer_reset_encoder.unwrap()(ctx, peer) },
        0
    );
    assert_eq!(prepare(&[0.3; 5], &mut output, 1, &mut result), 0);
    assert_eq!((result.packet_frames, result.source_frames), (160, 5));
    assert_eq!(send(&output[..result.encoded_bytes], 160, 40), 1);
    tokio::time::sleep(Duration::from_millis(12)).await;
    let final_unit = rx.receive(now_ns()).unwrap();
    assert_eq!(&final_unit.samples()[..5], [0.3; 5]);
    assert_eq!(&final_unit.samples()[5..], [0.; 155]);
    assert!(events.send(
        now_ns(),
        Event {
            expires: final_unit.expires - 1,
            token: final_unit.token,
            ..ack
        }
    ));
    tokio::time::sleep(Duration::from_millis(12)).await;
    assert_eq!(send(&output[..result.encoded_bytes], 160, 40), 1);
    assert!(rx.receive(now_ns()).is_none());
    tx.abort();
    back.abort();
    let _ = tx.await;
    let _ = back.await;
    assert_eq!(send(&output[..result.encoded_bytes], 160, 40), -1);
    unsafe { descriptor.peer_destroy.unwrap()(ctx, peer) };
}

#[test]
fn only_live_scheduled_owners_prepare_one_finite_period() {
    assert!(unsafe { GatewayAdmission::standalone(ptr::null()) }.is_none());
    for case in ["short", "long", "retired", "legacy", "no-events"] {
        let mut f = fixture();
        match case {
            "short" => f.route.rate = 0,
            "long" => f.route.rate = 96000,
            "retired" => drop(f.owner),
            "legacy" => f.route.scheduled = None,
            _ => f.route.signals = None,
        }
        assert!(gateway::wrap(account(), &caller(), f.route).is_none());
    }
    let f = fixture();
    let mut peer = gateway::wrap(account(), &caller(), f.route).unwrap();
    let HostPeer::Iax(Asl::Gateway(handle)) = &mut *peer else {
        panic!()
    };
    let mut output = [0; 8];
    let mut result: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
    assert_eq!(handle.prepare(&[], &mut output, 2, &mut result), -1);
    assert_eq!(handle.prepare(&[f32::NAN], &mut output, 0, &mut result), -1);
    assert_eq!(handle.prepare(&[], &mut output, 1, &mut result), 0);
    assert_eq!(handle.send(&[], 1, 0), Err(()));
    assert_eq!(handle.prepare(&[0.2; 160], &mut output, 0, &mut result), 0);
    let original = output;
    assert_eq!(handle.prepare(&[], &mut output, 0, &mut result), -1);
    assert_eq!(handle.send(&[0; 8], 160, 0), Err(()));
    assert_eq!(handle.send(&output, 80, 0), Err(()));
    assert_eq!(handle.send(&output, 160, u32::MAX - 1000), Err(()));
    assert_eq!(handle.send(&output, 160, 0), Ok(false));
    for stamp in [20, 40] {
        assert_eq!(handle.reset(), 0);
        assert_eq!(handle.prepare(&[0.2; 160], &mut output, 0, &mut result), 0);
        assert_eq!(handle.send(&original, 160, stamp), Err(()));
        assert_eq!(handle.send(&output, 160, stamp), Ok(false));
    }
    drop(f.owner);
    assert_eq!(handle.reset(), 0);
    assert_eq!(handle.prepare(&[], &mut output, 1, &mut result), -1);
}

#[tokio::test]
async fn serial_input_keeps_gaps_and_events_and_never_confirms_a_failed_submission() {
    unsafe extern "C" fn capture(ctx: *mut c_void, kind: u32, data: *const c_void, count: usize) {
        let seen = unsafe { &mut *ctx.cast::<Vec<(u32, usize, u8)>>() };
        let value = match kind {
            2 => unsafe { *data.cast::<u8>() },
            3 => (unsafe { *data.cast::<f32>() } * 10.) as u8,
            _ => 0,
        };
        seen.push((kind, count, value));
    }
    let Fixture {
        route,
        owner,
        remote,
        mut audio,
        mut events,
        mut rx,
    } = fixture();
    let host = HostServicesOwner::new(None).unwrap();
    let d = host.descriptor();
    let peer = Box::into_raw(gateway::wrap(account(), &caller(), route).unwrap()).cast::<c_void>();
    let mut seen = Vec::<(u32, usize, u8)>::new();
    let read = |out: &mut Vec<(u32, usize, u8)>| unsafe {
        d.peer_read.unwrap()(d.context, peer, Some(capture), ptr::from_mut(out).cast())
    };
    let tx = tokio::spawn(owner.run());
    let back = tokio::spawn(remote.run());
    let expires = now_ns() + 2_000_000_000;
    for (kind, token) in [
        (Kind::Key(true), 1),
        (Kind::Digit(b'D'), 1),
        (Kind::Key(false), 2),
    ] {
        assert!(events.send(
            now_ns(),
            Event {
                kind,
                token,
                expires
            }
        ));
        tokio::time::sleep(Duration::from_millis(12)).await;
        assert_eq!(read(&mut seen), 0);
    }
    assert!(audio.publish(now_ns(), 17, expires, &[0.4; 40]));
    tokio::time::sleep(Duration::from_millis(12)).await;
    for _ in 0..3 {
        assert_eq!(read(&mut seen), 0);
    }
    assert_eq!(
        seen,
        [(4, 0, 0), (2, 1, b'D'), (5, 0, 0), (6, 17, 0), (3, 40, 4)]
    );
    let mut bytes = [0; 8];
    let mut report: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
    report.struct_size = size_of_val(&report) as u32;
    unsafe {
        assert_eq!(
            d.peer_prepare_audio.unwrap()(
                d.context,
                peer,
                [0.2; 160].as_ptr(),
                160,
                bytes.as_mut_ptr(),
                8,
                0,
                &mut report
            ),
            0
        );
        assert_eq!(
            d.peer_send_prepared.unwrap()(d.context, peer, bytes.as_ptr(), 8, 160, 50),
            1
        );
    }
    tokio::time::sleep(Duration::from_millis(12)).await;
    let unit = rx.receive(now_ns()).unwrap();
    assert!(events.send(
        now_ns(),
        Event {
            kind: Kind::Audio(false),
            token: unit.token,
            expires: unit.expires
        }
    ));
    tokio::time::sleep(Duration::from_millis(12)).await;
    assert_eq!(
        unsafe { d.peer_send_prepared.unwrap()(d.context, peer, bytes.as_ptr(), 8, 160, 50) },
        -1
    );
    tx.abort();
    back.abort();
    let _ = tx.await;
    let _ = back.await;
    assert_eq!(read(&mut seen), abi::RPTADV_PEER_REMOTE_HANGUP);
    unsafe { d.peer_destroy.unwrap()(d.context, peer) };
}

#[tokio::test]
async fn a_paused_owner_discards_expired_notifications_and_never_replays_ambiguous_audio() {
    let Fixture {
        mut route,
        owner,
        remote,
        audio: _audio,
        mut events,
        mut rx,
    } = fixture();
    let now = now_ns();
    let expires = now + 2_000_000_000;
    let token = route
        .signals
        .as_mut()
        .unwrap()
        .digit(now, b'2', expires)
        .unwrap();
    let mut peer = gateway::wrap(account(), &caller(), route).unwrap();
    let HostPeer::Iax(Asl::Gateway(handle)) = &mut *peer else {
        panic!()
    };
    let tx = tokio::spawn(owner.run());
    let back = tokio::spawn(remote.run());
    tokio::time::sleep(Duration::from_millis(12)).await;
    assert_eq!(
        events.receive(now_ns()),
        Some(Event {
            kind: Kind::Digit(b'2'),
            token,
            expires
        })
    );
    assert!(events.send(
        now_ns(),
        Event {
            kind: Kind::DigitReceipt(true),
            token,
            expires
        }
    ));
    assert!(events.send(
        now_ns(),
        Event {
            kind: Kind::Key(true),
            token: 1,
            expires: now_ns() + 100_000_000
        }
    ));
    tokio::time::sleep(Duration::from_millis(12)).await;
    let mut bytes = [0; 8];
    let mut report: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
    assert_eq!(handle.prepare(&[0.2; 160], &mut bytes, 0, &mut report), 0);
    let timestamp = handle.elapsed();
    assert_eq!(handle.send(&bytes, 160, timestamp), Ok(false));
    tokio::time::sleep(Duration::from_millis(12)).await;
    let unit = rx.receive(now_ns()).unwrap();
    assert_eq!(unit.timestamp_ms, timestamp);
    tokio::time::sleep(Duration::from_millis(225)).await;
    assert_eq!(handle.send(&bytes, 160, timestamp), Err(()));
    unsafe extern "C" fn count(ctx: *mut c_void, _: u32, _: *const c_void, _: usize) {
        unsafe { *ctx.cast::<usize>() += 1 }
    }
    let mut calls = 0usize;
    assert_eq!(
        unsafe { handle.read(count, ptr::from_mut(&mut calls).cast()) },
        0
    );
    assert_eq!(calls, 0);
    assert!(rx.receive(now_ns()).is_none());
    tx.abort();
    back.abort();
}

#[test]
fn supervised_source_clock_crosses_the_native_timestamp_wrap() {
    let origin = 8_000_000_000;
    let wrapping = origin + (1u64 << 32) * 1_000_000;
    assert_eq!(gateway::birth(origin, origin, u32::MAX), origin - 1_000_000);
    assert_eq!(
        gateway::birth(origin, wrapping + 2_000_000, u32::MAX),
        wrapping - 1_000_000
    );
    assert_eq!(
        gateway::birth(origin, wrapping - 1_000_000, 1),
        wrapping + 1_000_000
    );
}

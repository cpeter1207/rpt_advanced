//! Callback-owner accounting is independent of any external provider.
use super::super::pcm_grant;
use super::*;
use std::os::fd::AsFd;
use uuid::Uuid;

#[test]
fn complete_only_the_exact_current_turn_and_reject_moved_ends() {
    let id = Attachment {
        endpoint: Uuid::new_v4(),
        sequence: 42,
    };
    let lease = Lease {
        terminal: Default::default(),
        key: Binding {
            port: Uuid::new_v4(),
            account: Uuid::new_v4(),
            version: Uuid::new_v4(),
            proxy_credential_version: None,
            label: 42,
        },
        id,
        closed: false.into(),
        connected: false.into(),
        finish: 0.into(),
        end: 0.into(),
        disposition: 0.into(),
    };
    let first = Finish {
        attachment: id,
        token: 1,
        end: 640,
    };
    let later = Finish {
        attachment: id,
        token: 2,
        end: 1280,
    };
    assert!(lease.observe(None).unwrap().is_none());
    for wrong in [
        Finish {
            attachment: Attachment { sequence: 0, ..id },
            ..first
        },
        Finish { token: 0, ..first },
        Finish {
            token: u64::MAX,
            ..first
        },
        later,
    ] {
        assert!(lease.observe(Some(wrong)).is_err());
    }
    assert!(lease.observe(Some(first)).unwrap().is_none());
    assert!(lease.observe(Some(later)).is_err());
    lease.disposition.store(5, Ordering::Release);
    assert!(lease.observe(Some(Finish { end: 641, ..first })).is_err());
    assert!(lease.observe(Some(first)).unwrap() == Some((first, true)));
    lease.confirm(first);
    assert!(lease.observe(Some(first)).is_err());
    assert!(lease.observe(Some(Finish { end: 0, ..later })).is_err());
    assert!(lease.observe(Some(later)).unwrap().is_none());
    assert!(lease.observe(Some(first)).is_err());
    lease.disposition.store(10, Ordering::Release);
    assert!(lease.observe(Some(later)).unwrap() == Some((later, false)));
}

#[test]
fn encoder_retains_partial_pcm_and_only_emits_an_opaque_reference() {
    let mut tx = Transmit::default();
    let mut result: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
    let mut bytes = [0xff; 8];
    assert_eq!(tx.prepare(&[], &mut bytes, 2, &mut result), -1);
    assert_eq!(tx.prepare(&[0.25], &mut bytes[..7], 0, &mut result), -1);
    assert_eq!(tx.prepare(&[], &mut bytes, 1, &mut result), 0);
    assert_eq!(result.encoded_bytes, 0);
    assert_eq!(tx.prepare(&[0.5; 160], &mut bytes, 0, &mut result), 1);
    assert_eq!(tx.prepare(&[0.25; 80], &mut bytes, 1, &mut result), 0);
    assert_eq!(result.source_frames, 240);
    assert_eq!(result.packet_frames, 640);
    assert_eq!(result.encoded_bytes, 8);
    assert_eq!(bytes, [0; 8]);
    assert_eq!(tx.samples[239], 0.25);
    assert_eq!(tx.samples[240], 0.);
    assert_eq!(tx.prepare(&[], &mut bytes, 1, &mut result), -1);
    assert_eq!(tx.reset(), 0);
    assert_eq!(tx.prepare(&[0.5; PACKET], &mut bytes, 0, &mut result), 0);
    assert_eq!(u64::from_le_bytes(bytes), 641);
}

use crate::host_services::{HostServicesOwner, PeerHandle};
use std::{ffi::c_void, ptr};

unsafe extern "C" fn tick(p: *mut c_void) -> i32 {
    unsafe { &*p.cast::<AtomicBool>() }.store(true, Ordering::Release);
    0
}
unsafe extern "C" fn gap(_: *mut c_void, _: u64, n: u32) -> u32 {
    n
}
unsafe extern "C" fn audio(_: *mut c_void, _: u64, _: *const f32, n: usize, _: u32) -> usize {
    n.min(12)
}
#[tokio::test]
async fn product_callbacks_join_before_teardown_and_reject_revoked_audio() {
    let owner = HostServicesOwner::new(None).unwrap();
    let h = owner.descriptor();
    let call = super::super::tests::outbound();
    let grant = rptadv_echo_ipc::Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        sequence: 7,
    };
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let offer = super::super::tests::sdk()
        .offer(a.as_fd(), &pcm_grant(call, grant))
        .unwrap();
    let (mut remote, mut remote_audio) = super::super::tests::sdk()
        .accept_offer(b.as_fd(), &pcm_grant(call, grant))
        .unwrap();
    let mut remote_events = remote.open_events().unwrap();
    let remote = tokio::spawn(super::super::tests::run_pump(remote));
    let (mut worker, mut audio_queue) = offer.confirm().unwrap();
    let window = worker.claim_lease(&mut audio_queue).unwrap();
    let events = worker.open_events().unwrap();
    let attachment = Attachment {
        endpoint: call.endpoint,
        sequence: grant.sequence,
    };
    let (mut peer, lease, task, mut reports) = Peer::new(
        call,
        Endpoint {
            sdk: super::super::tests::sdk(),
            window,
            grant: pcm_grant(call, grant),
            attachment,
            pump: worker,
            audio: audio_queue,
            events,
            identity: Identity {
                text: false,
                node: call.remote,
                generation: 1,
                callsign: "N0CALL".into(),
                source: None,
            },
        },
    );
    assert!(!peer.selected(|| false));
    let absent = echo::ByteSpan {
        data: ptr::null(),
        length: 0,
    };
    assert_eq!(unsafe { peer.send_text(absent, absent) }, -1);
    peer.identity.text = true;

    let peer = Box::into_raw(Box::new(PeerHandle::Echo(peer))).cast();
    let c = h.context;
    let mut sink = echo::PcmSink {
        struct_size: size_of::<echo::PcmSink>() as u32,
        abi_version: 1,
        context: ptr::null_mut(),
        audio: Some(audio),
        gap: Some(gap),
    };
    let read = |completion, sink: *const echo::PcmSink| {
        let mut out: abi::rptadv_peer_source_result_v1 = unsafe { std::mem::zeroed() };
        out.struct_size = size_of_val(&out) as u32;
        out.abi_version = 1;
        let rc = unsafe {
            h.peer_read_source.unwrap()(
                c,
                peer,
                completion,
                sink.cast(),
                None,
                ptr::null_mut(),
                &mut out,
            )
        };
        (rc, out)
    };
    // SAFETY: a unique peer drives all borrows serially. The separate tick
    // only touches its own live atomic until explicitly stopped and joined.
    unsafe {
        let span = || abi::rptadv_peer_bytes_v1 {
            data: ptr::null(),
            length: 0,
        };
        assert_eq!(h.peer_send_human_text.unwrap()(c, peer, span(), span()), -1);
        assert_eq!(h.peer_rate.unwrap()(c, peer), 8000);
        assert_eq!(h.peer_ready.unwrap()(c, peer), -1);
        assert!(
            matches!(&*peer.cast::<PeerHandle>(), PeerHandle::Echo(gateway) if u32::from(gateway.state() == 1) == 0)
        );
        let mut observed: abi::rptadv_peer_observation_v1 = std::mem::zeroed();
        observed.struct_size = size_of_val(&observed) as u32;
        observed.abi_version = 1;
        assert_eq!(h.peer_observe.unwrap()(c, peer, &mut observed), 0);
        assert_eq!((observed.echo_valid, observed.echo_state), (1, 0));
        assert!(
            lease
                .connection(Some(Attachment {
                    sequence: 0,
                    ..attachment
                }))
                .is_err()
        );
        assert_eq!(h.peer_ready.unwrap()(c, peer), -1);
        assert!(
            matches!(&*peer.cast::<PeerHandle>(), PeerHandle::Echo(gateway) if u32::from(gateway.state() == 1) == 0)
        );
        lease.connection(Some(attachment)).unwrap();
        assert_eq!(h.peer_ready.unwrap()(c, peer), -1);
        assert!(
            matches!(&*peer.cast::<PeerHandle>(), PeerHandle::Echo(gateway) if u32::from(gateway.state() == 1) == 1)
        );
        let bytes = [b'z'; 4097];
        let value = |length| abi::rptadv_peer_bytes_v1 {
            data: bytes.as_ptr(),
            length,
        };
        let chat = h.peer_send_human_text.unwrap();
        for (sender, body) in [
            (span(), value(1)),
            (value(1), span()),
            (value(65), value(1)),
            (value(1), value(4097)),
            (value(1), value(0)),
        ] {
            assert_eq!(chat(c, peer, sender, body), -1);
        }
        for _ in 0..8 {
            assert_eq!(chat(c, peer, value(64), value(4096)), 0);
        }
        assert_eq!(chat(c, peer, value(1), value(1)), -1);
        assert!(reports.text.queue(
            rptadv_echo_ipc::exchange::Text::copy(b"name", b"literal", call.expires).unwrap()
        ));
        let (rc, result) = read(0, &sink);
        assert_eq!((rc, result.progress), (0, 1));
        assert_eq!(h.peer_observe.unwrap()(c, peer, &mut observed), 0);
        assert_eq!(observed.echo_state, 1);
        reports.publish(echo::PeerObservation {
            state: 2,
            first_cause: 4,
            codec_plc_samples: 640,
            ingress_full_packets: 12,
            ingress_queued_packets: 3,
            ingress_capacity_packets: 64,
            ingress_retained_bytes: 123,
            ..Default::default()
        });
        assert_eq!(h.peer_observe.unwrap()(c, peer, &mut observed), 0);
        assert_eq!(
            (
                observed.echo_valid,
                observed.echo_state,
                observed.echo_first_cause,
                observed.echo_codec_plc_samples
            ),
            (1, 1, 4, 640)
        );
        assert_eq!(
            (
                observed.ingress_overflow_drops,
                observed.ingress_queued_packets,
                observed.ingress_capacity_packets,
                observed.echo_ingress_bytes
            ),
            (12, 3, 64, 123)
        );
        assert_eq!(h.peer_set_deadline.unwrap()(c, peer, 1), 0);
        assert!(h.peer_elapsed_ms.unwrap()(c, peer) < 8_000);
        let attach = h.peer_step_attach.unwrap();
        let mut token = ptr::null_mut();
        let ran = AtomicBool::new(false);
        let tick_context = ptr::from_ref(&ran).cast_mut().cast();
        assert_eq!(attach(c, peer, None, tick_context, &mut token), -1);
        assert_eq!(attach(c, peer, Some(tick), tick_context, &mut token), 0);
        let mut second = ptr::null_mut();
        assert_eq!(attach(c, peer, Some(tick), tick_context, &mut second), -1);
        h.peer_step_wake.unwrap()(c, token);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !ran.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        h.peer_step_stop.unwrap()(c, token);
        h.peer_step_detach.unwrap()(c, token);
        let send = h.peer_send_prepared.unwrap();
        assert_eq!(send(c, peer, ptr::null(), 0, 0, 0), 0);
        assert_eq!(send(c, peer, ptr::null(), 0, 640, 0), -1);
        let samples = [0.25; 640];
        let mut slot = [0u8; 8];
        let mut frame: abi::rptadv_codec_encode_result_v1 = std::mem::zeroed();
        frame.struct_size = size_of_val(&frame) as u32;
        assert_eq!(
            h.peer_prepare_audio.unwrap()(
                c,
                peer,
                samples.as_ptr(),
                640,
                slot.as_mut_ptr(),
                8,
                0,
                &mut frame
            ),
            0
        );
        assert_eq!(send(c, peer, slot.as_ptr(), 8, 320, 0), -1);
        slot[0] ^= 1;
        assert_eq!(send(c, peer, slot.as_ptr(), 8, 640, 0), -1);
    }
    assert_eq!(read(1, &sink).0, -1);
    assert_eq!(read(0, ptr::null()).0, 0);
    sink.abi_version = 2;
    assert_eq!(read(0, &sink).0, -1);
    sink.abi_version = 1;
    let now = super::super::tests::sdk().now_ns();
    assert!(remote_audio.publish(now, 4, call.expires, &[0.1; 24]));
    for (i, kind) in [
        pcm::EventKind::RemoteKey(true),
        pcm::EventKind::RemoteKey(false),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            remote_events
                .send(
                    now,
                    pcm::Event {
                        kind,
                        token: i as u64 + 1,
                        expires: call.expires
                    }
                )
                .unwrap()
        );
    }
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        let mut progressed = 0;
        let mut edges = Vec::new();
        while progressed < 3 || edges.len() < 2 {
            let (rc, out) = read(0, &sink);
            assert_eq!(rc, 0);
            progressed += u32::from(out.progress == 1);
            if out.activity != 0 {
                edges.push(out.activity)
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(edges, [1, 2]);
    })
    .await
    .unwrap();
    let first = Finish {
        attachment,
        end: 28,
        token: 1,
    };
    assert!(lease.observe(Some(first)).unwrap().is_none());
    assert_eq!(read(0, &sink).1.finish_pending, 1);
    assert_eq!(read(2, &sink).0, 0);
    assert!(lease.observe(Some(first)).unwrap() == Some((first, false)));
    let later = Finish {
        attachment,
        end: 32,
        token: 2,
    };
    assert!(lease.observe(Some(later)).unwrap().is_none());
    assert_eq!(read(0, &sink).1.finish_pending, 0);
    tokio::time::sleep(std::time::Duration::from_millis(260)).await;
    unsafe extern "C" fn over_gap(_: *mut c_void, _: u64, n: u32) -> u32 {
        n + 1
    }
    unsafe extern "C" fn no_gap(_: *mut c_void, _: u64, _: u32) -> u32 {
        0
    }
    unsafe extern "C" fn over_audio(
        _: *mut c_void,
        _: u64,
        _: *const f32,
        n: usize,
        _: u32,
    ) -> usize {
        n + 1
    }
    sink.gap = None;
    let PeerHandle::Echo(p) = (unsafe { &*peer.cast::<PeerHandle>() }) else {
        panic!()
    };
    unsafe {
        let mut out: abi::rptadv_peer_source_result_v1 = std::mem::zeroed();
        assert_eq!(p.read(0, Some(&sink), |_| {}, &mut out), -1);
    }
    sink.gap = Some(over_gap);
    assert_eq!(read(0, &sink).0, -1);
    sink.gap = Some(no_gap);
    assert_eq!(read(0, &sink).1.progress, 2);
    sink.gap = Some(gap);
    assert_eq!(read(0, &sink).1.progress, 1);
    assert_eq!(read(0, &sink).1.finish_pending, 1);
    assert_eq!(read(1, &sink).0, 0);
    // The serialized owner rejects impossible sink credit without consuming
    // a retained block, then discards the retained block on deadline.
    sink.audio = Some(over_audio);
    assert!(remote_audio.publish(
        super::super::tests::sdk().now_ns(),
        32,
        call.expires,
        &[0.25; 8]
    ));
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while read(0, &sink).0 == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    sink.audio = None;
    let PeerHandle::Echo(p) = (unsafe { &*peer.cast::<PeerHandle>() }) else {
        panic!()
    };
    unsafe {
        let mut out: abi::rptadv_peer_source_result_v1 = std::mem::zeroed();
        assert_eq!(p.read(0, Some(&sink), |_| {}, &mut out), -1);
        assert_eq!(
            p.serial(|io| io
                .rx
                .read(&mut io.audio, &lease, call.expires, &sink, &mut out)),
            0
        );
    }
    sink.audio = Some(audio);
    assert!(
        remote_events
            .send(
                super::super::tests::sdk().now_ns(),
                pcm::Event {
                    kind: pcm::EventKind::Audio(false),
                    token: 0,
                    expires: call.expires
                }
            )
            .unwrap()
    );
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while read(0, &sink).0 == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    lease.revoke();
    assert!(!p.selected(|| true));
    assert_eq!(read(0, &sink).1.state, 3);
    unsafe {
        assert_eq!(h.peer_reset_encoder.unwrap()(c, peer), -1);
        assert_eq!(h.peer_ready.unwrap()(c, peer), -1);
        assert!(
            matches!(&*peer.cast::<PeerHandle>(), PeerHandle::Echo(gateway) if u32::from(gateway.state() == 1) == 0)
        );
        h.peer_destroy.unwrap()(c, peer);
    }
    task.abort();
    remote.abort();
}

#[tokio::test]
async fn admission_requires_both_a_source_and_live_authority() {
    use crate::host_services::incoming_claimed;
    static OFFERED: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn reject(_: *const abi::rptadv_incoming_peer_v1, _: *mut c_void) -> i32 {
        OFFERED.store(true, Ordering::Release);
        1
    }
    for revoked in [false, true] {
        let call = super::super::tests::outbound();
        let grant = rptadv_echo_ipc::Grant {
            station: Uuid::new_v4(),
            worker: Uuid::new_v4(),
            sequence: 1,
        };
        let (a, b) = tokio::net::UnixStream::pair().unwrap();
        let offer = super::super::tests::sdk()
            .offer(a.as_fd(), &pcm_grant(call, grant))
            .unwrap();
        let _hold = super::super::tests::sdk()
            .accept_offer(b.as_fd(), &pcm_grant(call, grant))
            .unwrap();
        let (mut worker, mut audio) = offer.confirm().unwrap();
        let window = worker.claim_lease(&mut audio).unwrap();
        let events = worker.open_events().unwrap();
        let (peer, lease, task, _reports) = Peer::new(
            call,
            Endpoint {
                sdk: super::super::tests::sdk(),
                window,
                grant: pcm_grant(call, grant),
                attachment: Attachment {
                    endpoint: call.endpoint,
                    sequence: 1,
                },
                pump: worker,
                audio,
                events,
                identity: Identity {
                    text: false,
                    node: call.remote,
                    generation: 1,
                    callsign: "N0CALL".into(),
                    source: revoked.then(|| "127.0.0.2:5199".parse().unwrap()),
                },
            },
        );
        if revoked {
            lease.revoke();
        }
        unsafe { incoming_claimed(reject, peer) };
        assert!(!OFFERED.load(Ordering::Acquire));
        task.abort();
    }
}

#[test]
fn contiguous_audio_waits_for_exact_sink_credit_and_survives_a_partial_write() {
    unsafe extern "C" fn overrun(_: *mut c_void, _: u64, _: *const f32, n: usize, _: u32) -> usize {
        n + 1
    }
    unsafe extern "C" fn busy(_: *mut c_void, _: u64, _: *const f32, _: usize, _: u32) -> usize {
        0
    }

    let sdk = super::super::tests::sdk();
    let call = super::super::tests::outbound();
    let grant = rptadv_echo_ipc::Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        sequence: 7,
    };
    let lease = Lease {
        terminal: Default::default(),
        key: call.key,
        id: Attachment {
            endpoint: call.endpoint,
            sequence: grant.sequence,
        },
        closed: false.into(),
        connected: true.into(),
        finish: 0.into(),
        end: 0.into(),
        disposition: 0.into(),
    };
    let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
    let wire = pcm_grant(call, grant);
    let offer = sdk.offer(a.as_fd(), &wire).unwrap();
    let (mut worker, mut sender) = sdk.accept_offer(b.as_fd(), &wire).unwrap();
    let (mut owner, mut receiver) = offer.confirm().unwrap();
    let mut rx = Receive::default();
    let mut sink = echo::PcmSink {
        struct_size: size_of::<echo::PcmSink>() as u32,
        abi_version: 1,
        context: ptr::null_mut(),
        audio: None,
        gap: Some(gap),
    };
    for (position, kind) in [(0, 0), (24, 1), (48, 2), (72, 3)] {
        let now = sdk.now_ns();
        assert!(sender.publish(now, position, call.expires, &[0.25; 24]));
        worker.turn(now).unwrap();
        owner.turn(now).unwrap();
        let mut read = |rx: &mut Receive, sink: &echo::PcmSink| {
            // The callbacks ignore context. Output is a plain C value record.
            let mut out = unsafe { std::mem::zeroed() };
            let rc = unsafe { rx.read(&mut receiver, &lease, now, sink, &mut out) };
            (rc, out.progress)
        };
        sink.audio = match kind {
            0 => None,
            1 => Some(overrun),
            2 => Some(busy),
            _ => Some(audio),
        };
        if kind == 3 {
            assert_eq!(read(&mut rx, &sink), (0, 1));
        } else {
            let expected = if kind == 2 { (0, 2) } else { (-1, 0) };
            assert_eq!(read(&mut rx, &sink), expected);
            assert_eq!(rx.position, position);
            assert_eq!(read(&mut rx, &sink), expected);
            assert_eq!(rx.position, position);
            sink.audio = Some(audio);
            assert_eq!(read(&mut rx, &sink), (0, 1));
        }
        assert_eq!(rx.position, position + 12);
        assert!(rx.retained.is_some());
        assert_eq!(read(&mut rx, &sink), (0, 1));
        assert_eq!(rx.position, position + 24);
        assert!(rx.retained.is_none());
    }
}

#[tokio::test]
async fn revoked_playback_authority_remains_revoked_in_a_retained_callback() {
    let sdk = super::super::tests::sdk();
    let call = super::super::tests::outbound();
    let grant = rptadv_echo_ipc::Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        sequence: 7,
    };
    let wire = pcm_grant(call, grant);
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let offered = sdk.offer(a.as_fd(), &wire).unwrap();
    let (mut worker, mut sender) = sdk.accept_offer(b.as_fd(), &wire).unwrap();
    let (mut pump, mut receiver) = offered.confirm().unwrap();
    let window = pump.claim_lease(&mut receiver).unwrap();
    let events = pump.open_events().unwrap();
    let attachment = Attachment {
        endpoint: call.endpoint,
        sequence: grant.sequence,
    };
    let (peer, lease, task, _reports) = Peer::new(
        call,
        Endpoint {
            sdk: sdk.clone(),
            window,
            grant: wire,
            attachment,
            pump,
            audio: receiver,
            events,
            identity: Identity {
                text: false,
                node: call.remote,
                generation: 1,
                callsign: "N0CALL".into(),
                source: None,
            },
        },
    );
    let witness = peer.callback_current();
    assert!(witness());
    lease.connection(Some(attachment)).unwrap();
    assert!(peer.selected(|| true));
    let now = sdk.now_ns();
    assert!(sender.publish(now, 0, call.expires, &[0.25; 24]));
    worker.turn(now).unwrap();

    // A callback retained across a teardown may not claim pending audio.
    lease.revoke();
    assert!(!witness());
    assert!(!peer.current());
    let sink = echo::PcmSink {
        struct_size: size_of::<echo::PcmSink>() as u32,
        abi_version: 1,
        context: ptr::null_mut(),
        audio: Some(audio),
        gap: Some(gap),
    };
    let mut result = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { peer.read(0, Some(&sink), |_| panic!("unexpected text"), &mut result) },
        0
    );
    assert_eq!(
        (result.state, result.progress, result.finish_pending),
        (3, 0, 0)
    );
    // The pump observes revocation and terminates on a real timer tick.
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(peer);
    assert!(!witness());
}

#[tokio::test]
async fn remote_pcm_owner_exit_retires_the_local_peer_without_a_control_revoke() {
    let sdk = super::super::tests::sdk();
    let call = super::super::tests::outbound();
    let grant = rptadv_echo_ipc::Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        sequence: 7,
    };
    let wire = pcm_grant(call, grant);
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let offered = sdk.offer(a.as_fd(), &wire).unwrap();
    let (worker, sender) = sdk.accept_offer(b.as_fd(), &wire).unwrap();
    let (mut pump, mut receiver) = offered.confirm().unwrap();
    let window = pump.claim_lease(&mut receiver).unwrap();
    let events = pump.open_events().unwrap();
    let attachment = Attachment {
        endpoint: call.endpoint,
        sequence: grant.sequence,
    };
    let (peer, lease, task, _reports) = Peer::new(
        call,
        Endpoint {
            sdk,
            window,
            grant: wire,
            attachment,
            pump,
            audio: receiver,
            events,
            identity: Identity {
                text: false,
                node: call.remote,
                generation: 1,
                callsign: "N0CALL".into(),
                source: None,
            },
        },
    );
    lease.connection(Some(attachment)).unwrap();
    assert!(peer.selected(|| true));
    assert!(!lease.revoked());
    // Release the original descriptor pair now that both PCM owners have
    // accepted their copies. Dropping the remote owner is ordinary teardown,
    // not a control-plane lease revocation.
    drop(a);
    drop(b);
    drop(sender);
    drop(worker);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(lease.revoked());
    assert!(!peer.current());
    assert_eq!(peer.state(), 3);
}

#[test]
fn late_pcm_never_replays_consumed_samples() {
    let sdk = super::super::tests::sdk();
    let call = super::super::tests::outbound();
    let grant = rptadv_echo_ipc::Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        sequence: 7,
    };
    let lease = Lease {
        terminal: Default::default(),
        key: call.key,
        id: Attachment {
            endpoint: call.endpoint,
            sequence: grant.sequence,
        },
        closed: false.into(),
        connected: true.into(),
        finish: 0.into(),
        end: 0.into(),
        disposition: 0.into(),
    };
    let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
    let wire = pcm_grant(call, grant);
    let offer = sdk.offer(a.as_fd(), &wire).unwrap();
    let (mut worker, mut sender) = sdk.accept_offer(b.as_fd(), &wire).unwrap();
    let (mut owner, mut receiver) = offer.confirm().unwrap();
    let sink = echo::PcmSink {
        struct_size: size_of::<echo::PcmSink>() as u32,
        abi_version: 1,
        context: ptr::null_mut(),
        audio: Some(audio),
        gap: Some(gap),
    };
    let mut rx = Receive::default();
    let now = sdk.now_ns();
    assert!(sender.publish(now, 0, call.expires, &[0.25; 24]));
    worker.turn(now).unwrap();
    owner.turn(now).unwrap();
    for _ in 0..2 {
        let mut out = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { rx.read(&mut receiver, &lease, now, &sink, &mut out) },
            0
        );
        assert_eq!(out.progress, 1);
    }
    assert_eq!(rx.position, 24);
    assert!(rx.retained.is_none());

    // A delayed duplicate must not advance the already-consumed cursor, whether
    // the native producer rejects it or it reaches the serialized receiver.
    std::thread::sleep(std::time::Duration::from_millis(3));
    let now = sdk.now_ns();
    let admitted = sender.publish(now, 0, call.expires, &[0.5; 24]);
    println!("duplicate admitted by native producer: {admitted}");
    worker.turn(now).unwrap();
    owner.turn(now).unwrap();
    let mut out = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { rx.read(&mut receiver, &lease, now, &sink, &mut out) },
        0
    );
    assert_eq!(out.progress, 0);
    assert_eq!(rx.position, 24);
    assert!(rx.retained.is_none());
}

#[tokio::test]
async fn host_source_callback_receives_the_exact_echo_text() {
    type Capture = Vec<(Vec<u8>, Vec<u8>)>;
    unsafe extern "C" fn capture(
        context: *mut c_void,
        sender: abi::rptadv_peer_bytes_v1,
        body: abi::rptadv_peer_bytes_v1,
    ) {
        let capture = unsafe { &mut *context.cast::<Capture>() };
        capture.push((
            unsafe { std::slice::from_raw_parts(sender.data, sender.length) }.to_vec(),
            unsafe { std::slice::from_raw_parts(body.data, body.length) }.to_vec(),
        ));
    }

    let owner = HostServicesOwner::new(None).unwrap();
    let h = owner.descriptor();
    let call = super::super::tests::outbound();
    let sdk = super::super::tests::sdk();
    let grant = rptadv_echo_ipc::Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        sequence: 1,
    };
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let offer = sdk.offer(a.as_fd(), &pcm_grant(call, grant)).unwrap();
    let _provider = sdk
        .accept_offer(b.as_fd(), &pcm_grant(call, grant))
        .unwrap();
    let (mut pump, mut pcm) = offer.confirm().unwrap();
    let window = pump.claim_lease(&mut pcm).unwrap();
    let events = pump.open_events().unwrap();
    let attachment = Attachment {
        endpoint: call.endpoint,
        sequence: grant.sequence,
    };
    let (peer, lease, task, mut reports) = Peer::new(
        call,
        Endpoint {
            sdk,
            window,
            grant: pcm_grant(call, grant),
            attachment,
            pump,
            audio: pcm,
            events,
            identity: Identity {
                text: true,
                node: call.remote,
                generation: 1,
                callsign: "N0CALL".into(),
                source: None,
            },
        },
    );
    lease.connection(Some(attachment)).unwrap();
    let peer = Box::into_raw(Box::new(PeerHandle::Echo(peer))).cast();
    let sink = echo::PcmSink {
        struct_size: size_of::<echo::PcmSink>() as u32,
        abi_version: 1,
        context: ptr::null_mut(),
        audio: Some(audio),
        gap: Some(gap),
    };
    let mut output: abi::rptadv_peer_source_result_v1 = unsafe { std::mem::zeroed() };
    output.struct_size = size_of_val(&output) as u32;
    output.abi_version = 1;
    let mut captured: Capture = Vec::new();
    assert!(
        reports
            .text
            .queue(exchange::Text::copy(b"operator", b"local test text", call.expires).unwrap())
    );
    assert_eq!(
        unsafe {
            h.peer_read_source.unwrap()(
                h.context,
                peer,
                0,
                ptr::from_ref(&sink).cast(),
                Some(capture),
                ptr::from_mut(&mut captured).cast(),
                &mut output,
            )
        },
        0
    );
    assert_eq!(output.progress, 1);
    assert_eq!(
        captured,
        [(b"operator".to_vec(), b"local test text".to_vec())]
    );
    unsafe { h.peer_destroy.unwrap()(h.context, peer) };
    assert!(lease.closed.load(Ordering::Acquire));
    task.abort();
}

#[tokio::test]
async fn refused_current_echo_incoming_peer_retires_its_exact_lease() {
    use crate::host_services::incoming_claimed;
    static OFFERED: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn reject(
        request: *const abi::rptadv_incoming_peer_v1,
        peer: *mut c_void,
    ) -> i32 {
        if !peer.is_null() && !request.is_null() {
            let request = unsafe { &*request };
            let source =
                unsafe { std::slice::from_raw_parts(request.source.data, request.source.length) };
            OFFERED.store(
                request.protocol == 2 && source == b"127.0.0.2",
                Ordering::Release,
            );
        }
        1
    }
    let call = super::super::tests::outbound();
    let sdk = super::super::tests::sdk();
    let grant = rptadv_echo_ipc::Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        sequence: 1,
    };
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let offer = sdk.offer(a.as_fd(), &pcm_grant(call, grant)).unwrap();
    let _provider = sdk
        .accept_offer(b.as_fd(), &pcm_grant(call, grant))
        .unwrap();
    let (mut pump, mut pcm) = offer.confirm().unwrap();
    let window = pump.claim_lease(&mut pcm).unwrap();
    let events = pump.open_events().unwrap();
    let attachment = Attachment {
        endpoint: call.endpoint,
        sequence: grant.sequence,
    };
    let (peer, lease, task, _reports) = Peer::new(
        call,
        Endpoint {
            sdk,
            window,
            grant: pcm_grant(call, grant),
            attachment,
            pump,
            audio: pcm,
            events,
            identity: Identity {
                text: false,
                node: call.remote,
                generation: 1,
                callsign: "N0CALL".into(),
                source: Some("127.0.0.2:5199".parse().unwrap()),
            },
        },
    );
    assert!(peer.current());
    unsafe { incoming_claimed(reject, peer) };
    assert!(OFFERED.load(Ordering::Acquire));
    assert!(lease.closed.load(Ordering::Acquire));
    task.abort();
}

#[tokio::test]
async fn accepted_current_echo_incoming_peer_remains_owned_until_product_destroys_it() {
    use crate::host_services::incoming_claimed;
    use std::sync::atomic::AtomicPtr;
    static ACCEPTED: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

    unsafe extern "C" fn accept(
        request: *const abi::rptadv_incoming_peer_v1,
        peer: *mut c_void,
    ) -> i32 {
        if request.is_null() || peer.is_null() {
            return 1;
        }
        let request = unsafe { &*request };
        if request.protocol != 2 {
            return 1;
        }
        ACCEPTED.store(peer, Ordering::Release);
        0
    }

    let owner = HostServicesOwner::new(None).unwrap();
    let h = owner.descriptor();
    let call = super::super::tests::outbound();
    let sdk = super::super::tests::sdk();
    let grant = rptadv_echo_ipc::Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        sequence: 1,
    };
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let offer = sdk.offer(a.as_fd(), &pcm_grant(call, grant)).unwrap();
    let _provider = sdk
        .accept_offer(b.as_fd(), &pcm_grant(call, grant))
        .unwrap();
    let (mut pump, mut pcm) = offer.confirm().unwrap();
    let window = pump.claim_lease(&mut pcm).unwrap();
    let events = pump.open_events().unwrap();
    let attachment = Attachment {
        endpoint: call.endpoint,
        sequence: grant.sequence,
    };
    let (peer, lease, task, _reports) = Peer::new(
        call,
        Endpoint {
            sdk,
            window,
            grant: pcm_grant(call, grant),
            attachment,
            pump,
            audio: pcm,
            events,
            identity: Identity {
                text: false,
                node: call.remote,
                generation: 1,
                callsign: "N0CALL".into(),
                source: Some("127.0.0.2:5199".parse().unwrap()),
            },
        },
    );
    assert!(peer.current());
    unsafe { incoming_claimed(accept, peer) };
    let handle = ACCEPTED.swap(ptr::null_mut(), Ordering::AcqRel);
    assert!(!handle.is_null());
    assert!(!lease.closed.load(Ordering::Acquire));
    assert_eq!(unsafe { h.peer_rate.unwrap()(h.context, handle) }, 8000);
    unsafe { h.peer_destroy.unwrap()(h.context, handle) };
    assert!(lease.closed.load(Ordering::Acquire));
    task.abort();
}

#[tokio::test]
async fn late_pcm_after_rendered_gap_never_replays_consumed_samples() {
    #[derive(Default)]
    struct Capture {
        gaps: Vec<(u64, u32)>,
        pcm: Vec<(u64, Vec<f32>)>,
    }
    unsafe extern "C" fn capture_gap(context: *mut c_void, start: u64, count: u32) -> u32 {
        unsafe { &mut *context.cast::<Capture>() }
            .gaps
            .push((start, count));
        count
    }
    unsafe extern "C" fn capture_pcm(
        context: *mut c_void,
        start: u64,
        samples: *const f32,
        count: usize,
        _: u32,
    ) -> usize {
        let samples = unsafe { std::slice::from_raw_parts(samples, count) };
        unsafe { &mut *context.cast::<Capture>() }
            .pcm
            .push((start, samples.to_vec()));
        count
    }
    let sdk = super::super::tests::sdk();
    let call = super::super::tests::outbound();
    let grant = rptadv_echo_ipc::Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        sequence: 7,
    };
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let wire = pcm_grant(call, grant);
    let offered = sdk.offer(a.as_fd(), &wire).unwrap();
    let (worker, mut sender) = sdk.accept_offer(b.as_fd(), &wire).unwrap();
    let remote_task = tokio::spawn(super::super::tests::run_pump(worker));
    let (mut pump, mut receiver) = offered.confirm().unwrap();
    let window = pump.claim_lease(&mut receiver).unwrap();
    let events = pump.open_events().unwrap();
    let attachment = Attachment {
        endpoint: call.endpoint,
        sequence: grant.sequence,
    };
    let (peer, lease, task, _reports) = Peer::new(
        call,
        Endpoint {
            sdk: sdk.clone(),
            window,
            grant: wire,
            attachment,
            pump,
            audio: receiver,
            events,
            identity: Identity {
                text: false,
                node: call.remote,
                generation: 1,
                callsign: "N0CALL".into(),
                source: None,
            },
        },
    );
    lease.connection(Some(attachment)).unwrap();
    let mut capture = Capture::default();
    let sink = echo::PcmSink {
        struct_size: size_of::<echo::PcmSink>() as u32,
        abi_version: 1,
        context: ptr::from_mut(&mut capture).cast(),
        audio: Some(capture_pcm),
        gap: Some(capture_gap),
    };
    let read = |completion| {
        let mut out = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe {
                peer.read(
                    completion,
                    Some(&sink),
                    |_| panic!("unexpected text"),
                    &mut out,
                )
            },
            0
        );
        out
    };

    // A finite source end may arrive before its missing audio. Let the real
    // 250 ms gap deadline run, then acknowledge the consumed silence.
    let finish = Finish {
        attachment,
        token: 1,
        end: 24,
    };
    assert!(lease.observe(Some(finish)).unwrap().is_none());
    assert_eq!(read(0).progress, 0);
    assert!(capture.gaps.is_empty());
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            if read(0).finish_pending == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(capture.gaps, [(0, 24)]);
    assert!(capture.pcm.is_empty());
    read(1);
    assert!(lease.observe(Some(finish)).unwrap() == Some((finish, true)));
    lease.confirm(finish);

    // The producer has not published these positions before. If late audio is
    // delivered after the gap, it must not replay samples already concealed.
    let now = sdk.now_ns();
    assert!(sender.publish(now, 0, call.expires, &[-0.5; 24]));
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let now = sdk.now_ns();
    assert!(sender.publish(now, 24, call.expires, &[0.25; 24]));
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while capture.pcm.is_empty() {
            read(0);
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(capture.gaps, [(0, 24)]);
    assert_eq!(capture.pcm, [(24, vec![0.25; 24])]);
    drop(peer);
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    remote_task.abort();
}

#[tokio::test]
async fn native_echo_attach_rejects_callback_revocation_and_retires_registration() {
    struct CallbackData {
        lease: Arc<Lease>,
        started: std::sync::mpsc::SyncSender<()>,
    }
    unsafe extern "C" fn revoke(context: *mut c_void) -> i32 {
        let data = unsafe { &*context.cast::<CallbackData>() };
        data.lease.revoke();
        let _ = data.started.try_send(());
        1
    }
    let owner = HostServicesOwner::new(None).unwrap();
    let h = owner.descriptor();
    let sdk = super::super::tests::sdk();
    let call = super::super::tests::outbound();
    let grant = rptadv_echo_ipc::Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        sequence: 7,
    };
    let wire = pcm_grant(call, grant);
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let offered = sdk.offer(a.as_fd(), &wire).unwrap();
    let (_worker, _sender) = sdk.accept_offer(b.as_fd(), &wire).unwrap();
    let (mut pump, mut receiver) = offered.confirm().unwrap();
    let window = pump.claim_lease(&mut receiver).unwrap();
    let events = pump.open_events().unwrap();
    let attachment = Attachment {
        endpoint: call.endpoint,
        sequence: grant.sequence,
    };
    let (peer, lease, task, _reports) = Peer::new(
        call,
        Endpoint {
            sdk: sdk.clone(),
            window,
            grant: wire,
            attachment,
            pump,
            audio: receiver,
            events,
            identity: Identity {
                text: false,
                node: call.remote,
                generation: 1,
                callsign: "N0CALL".into(),
                source: None,
            },
        },
    );
    lease.connection(Some(attachment)).unwrap();
    assert!(peer.selected(|| true));
    let current = peer.callback_current();
    let mut peer = Box::new(PeerHandle::Echo(peer));
    let raw = ptr::from_mut(peer.as_mut()).cast();
    let (started, finished) = std::sync::mpsc::sync_channel(1);
    let data = CallbackData {
        lease: lease.clone(),
        started,
    };
    let callback = ptr::from_ref(&data).cast_mut().cast();
    let mut token = ptr::null_mut();
    let mut info: abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
    info.struct_size = size_of_val(&info) as u32;
    info.abi_version = 1;
    assert_eq!(
        unsafe { h.peer_info.unwrap()(h.context, raw, &mut info) },
        0
    );
    crate::host_services::ECHO_ATTACH_TEST_WAIT.with(|wait| {
        assert!(wait.borrow_mut().replace(finished).is_none());
    });
    let status =
        unsafe { h.peer_step_attach.unwrap()(h.context, raw, Some(revoke), callback, &mut token) };
    // Keep the callback context alive even if a regression wrongly publishes a token.
    if !token.is_null() {
        unsafe { h.peer_step_detach.unwrap()(h.context, token) };
        panic!("revoked peer published a registration");
    }
    assert_eq!(status, -1);
    assert!(!current());
    assert_eq!(
        unsafe { h.peer_info.unwrap()(h.context, raw, &mut info) },
        -1
    );
    assert_eq!(
        unsafe { h.peer_step_attach.unwrap()(h.context, raw, Some(revoke), callback, &mut token) },
        -1
    );
    assert!(token.is_null());
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(peer);
    eprintln!("ACTUAL_NATIVE_ECHO_CALLBACK_REVOCATION_PASS");
}

#[tokio::test]
async fn native_provider_contract_echo_rejects_fifo_errors_and_expired_audio() {
    for mode in [1, 2, 3] {
        let sdk = crate::fault_gateway_pcm_sdk(mode);
        let call = super::super::tests::outbound();
        let grant = rptadv_echo_ipc::Grant {
            station: Uuid::new_v4(),
            worker: Uuid::new_v4(),
            sequence: 7,
        };
        let wire = pcm_grant(call, grant);
        let (a, b) = tokio::net::UnixStream::pair().unwrap();
        let offered = sdk.offer(a.as_fd(), &wire).unwrap();
        let (mut remote, mut sender) = sdk.accept_offer(b.as_fd(), &wire).unwrap();
        let (mut pump, mut receiver) = offered.confirm().unwrap();
        let window = pump.claim_lease(&mut receiver).unwrap();
        let events = pump.open_events().unwrap();
        let attachment = Attachment {
            endpoint: call.endpoint,
            sequence: grant.sequence,
        };
        if mode == 3 {
            let now = sdk.now_ns();
            assert!(sender.publish(now, 0, call.expires, &[0.25; 24]));
            remote.turn(now).unwrap();
            pump.turn(now).unwrap();
        }
        let (peer, lease, task, _reports) = Peer::new(
            call,
            Endpoint {
                sdk: sdk.clone(),
                window,
                grant: wire,
                attachment,
                pump,
                audio: receiver,
                events,
                identity: Identity {
                    text: false,
                    node: call.remote,
                    generation: 1,
                    callsign: "N0CALL".into(),
                    source: None,
                },
            },
        );
        lease.connection(Some(attachment)).unwrap();
        assert!(peer.selected(|| true));
        let sink = echo::PcmSink {
            struct_size: size_of::<echo::PcmSink>() as u32,
            abi_version: 1,
            context: ptr::null_mut(),
            audio: Some(audio),
            gap: Some(gap),
        };
        let mut out = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { peer.read(0, Some(&sink), |_| {}, &mut out) },
            if mode == 3 { 0 } else { -1 }
        );
        assert_eq!(out.progress, 0);
        drop(peer);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !task.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    eprintln!("ACTUAL_NATIVE_ECHO_CONTRACT_FAILURES_REFUSED");
}

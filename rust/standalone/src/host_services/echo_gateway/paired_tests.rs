//! Optional process half driven by the paired gateway's tests/station.py.
use super::*;
use crate::host_services::{PeerHandle, abi};
use std::sync::atomic::{AtomicBool, Ordering};

unsafe extern "C" fn current(_: *mut c_void) -> u32 {
    1
}

fn dial(host: &abi::rptadv_host_services_v11, target: &str) -> *mut c_void {
    let local = key().port.to_string();
    let mut raw = ptr::null_mut();
    // SAFETY: host and inputs remain live through this synchronous call.
    assert_eq!(
        unsafe {
            host.peer_dial.unwrap()(
                host.context,
                target.as_ptr().cast(),
                target.len(),
                local.as_ptr().cast(),
                local.len(),
                960,
                Some(current),
                ptr::null_mut(),
                &mut raw,
            )
        },
        0
    );
    assert!(!raw.is_null());
    assert!(echo_connected(raw));
    raw
}

unsafe extern "C" fn audio(ctx: *mut c_void, _: u64, data: *const f32, n: usize, _: u32) -> usize {
    let live = unsafe { &*ctx.cast::<AtomicBool>() };
    if unsafe { std::slice::from_raw_parts(data, n) }
        .iter()
        .any(|s| s.abs() > 0.01)
    {
        live.store(true, Ordering::Release);
    }
    n
}
unsafe extern "C" fn gap(_: *mut c_void, _: u64, n: u32) -> u32 {
    n
}
fn info(host: &abi::rptadv_host_services_v11, peer: *mut c_void) -> i32 {
    let mut info: abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
    info.struct_size = size_of_val(&info) as u32;
    info.abi_version = 1;
    let result = unsafe { host.peer_info.unwrap()(host.context, peer, &mut info) };
    if result == 0 {
        assert_eq!((info.protocol, info.capabilities), (2, 23));
        assert_ne!(info.account_generation, 0);
        assert_ne!(info.qso_generation, 0);
        assert_eq!(
            unsafe { std::slice::from_raw_parts(info.callsign.data, info.callsign.length) },
            b"N0CALL"
        );
    }
    result
}
unsafe extern "C" fn chat(
    context: *mut c_void,
    sender: abi::rptadv_peer_bytes_v1,
    body: abi::rptadv_peer_bytes_v1,
) {
    let valid = unsafe {
        std::slice::from_raw_parts(sender.data, sender.length) == b"N0CALL"
            && std::slice::from_raw_parts(body.data, body.length) == b"literal *1#"
    };
    unsafe { *context.cast::<bool>() = valid };
}
fn final_cause(host: &abi::rptadv_host_services_v11, peer: *mut c_void) -> u32 {
    let mut record: abi::rptadv_peer_observation_v1 = unsafe { std::mem::zeroed() };
    record.struct_size = size_of_val(&record) as u32;
    record.abi_version = 1;
    assert_eq!(
        unsafe { host.peer_observe.unwrap()(host.context, peer, &mut record) },
        0
    );
    assert_eq!((record.echo_state, record.echo_valid), (3, 1));
    assert!(record.echo_text_admitted > 0);
    record.echo_first_cause
}
fn exchange(host: &abi::rptadv_host_services_v11, peer: *mut c_void, wait_finish: bool) {
    assert_eq!(info(host, peer), 0);
    let active = AtomicBool::new(false);
    let sink = echo::PcmSink {
        struct_size: size_of::<echo::PcmSink>() as u32,
        abi_version: 1,
        context: ptr::from_ref(&active).cast_mut().cast(),
        audio: Some(audio),
        gap: Some(gap),
    };
    let samples: [f32; 640] = std::array::from_fn(|n| 0.25 * (n as f32 * 0.5).sin());
    let mut data = [0u8; 512];
    let mut frame: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
    frame.struct_size = size_of_val(&frame) as u32;
    let mut delivered = false;
    let mut keyed = false;
    let mut finished = false;
    let mut received = false;
    let mut text_sent = false;
    let mut diagnostics = false;
    let bytes = |s: &[u8]| abi::rptadv_peer_bytes_v1 {
        data: s.as_ptr(),
        length: s.len(),
    };
    let mut completion = 0;
    // SAFETY: the fixture provides the only serial owner of the prepared
    // handle. Every source borrow ends before the next operation.
    unsafe {
        assert_eq!(host.peer_reset_encoder.unwrap()(host.context, peer), 0);
        for (n, pcm) in samples.chunks(160).enumerate() {
            assert_eq!(
                host.peer_prepare_audio.unwrap()(
                    host.context,
                    peer,
                    pcm.as_ptr(),
                    pcm.len(),
                    data.as_mut_ptr(),
                    data.len(),
                    0,
                    &mut frame
                ),
                i32::from(n != 3)
            );
            assert_eq!(frame.consumed_frames, 160);
        }
        assert_eq!(frame.packet_frames, 640);
        assert_eq!(
            poll(|| {
                if !delivered {
                    let result = host.peer_send_prepared.unwrap()(
                        host.context,
                        peer,
                        data.as_ptr(),
                        frame.encoded_bytes,
                        frame.packet_frames,
                        0,
                    );
                    assert!(matches!(result, 0 | 1));
                    delivered = result == 0;
                }
                if delivered && !text_sent && echo_connected(peer) {
                    let send = host.peer_send_human_text.unwrap();
                    assert_eq!(send(host.context, peer, bytes(b""), bytes(b"ignored")), -1);
                    assert_eq!(
                        send(host.context, peer, bytes(b"K1ABC-R"), bytes(b"literal *1#")),
                        0
                    );
                    text_sent = true;
                }
                let mut counters: abi::rptadv_peer_observation_v1 = std::mem::zeroed();
                counters.struct_size = size_of_val(&counters) as u32;
                counters.abi_version = 1;
                assert_eq!(
                    host.peer_observe.unwrap()(host.context, peer, &mut counters),
                    0
                );
                diagnostics |= counters.echo_valid == 1
                    && counters.echo_state == 1
                    && counters.echo_text_admitted > 0
                    && counters.egress_datagrams > 0
                    && counters.ingress_capacity_packets > 0;
                let mut out: abi::rptadv_peer_source_result_v1 = std::mem::zeroed();
                out.struct_size = size_of_val(&out) as u32;
                out.abi_version = 1;
                let result = host.peer_read_source.unwrap()(
                    host.context,
                    peer,
                    completion,
                    ptr::from_ref(&sink).cast(),
                    Some(chat),
                    ptr::from_mut(&mut received).cast(),
                    &mut out,
                );
                assert_eq!(result, 0);
                assert_ne!(out.state, 3);
                keyed |= out.activity == 1;
                finished |= completion == 1;
                completion = out.finish_pending;
                i32::from(
                    !(delivered
                        && received
                        && diagnostics
                        && keyed
                        && active.load(Ordering::Acquire)
                        && (!wait_finish || finished)),
                )
            }),
            0
        );
        if wait_finish {
            let PeerHandle::Echo(peer) = &*peer.cast::<PeerHandle>() else {
                panic!()
            };
            assert_eq!(poll(|| i32::from(!peer.finished())), 0);
            assert!(peer.window.expires() > super::super::tests::sdk().now_ns() + 120_000_000_000);
        }
    }
}

static INCOMING: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(ptr::null_mut());
unsafe extern "C" fn claim(raw: *const abi::rptadv_incoming_peer_v1, handle: *mut c_void) -> i32 {
    let request = unsafe { &*raw };
    let same = |span: abi::rptadv_peer_bytes_v1, data: &[u8]| {
        (unsafe { std::slice::from_raw_parts(span.data, span.length) }) == data
    };
    if request.protocol == 2
        && same(request.local, key().port.to_string().as_bytes())
        && same(request.source, b"127.0.0.2")
        && same(request.remote, b"123456")
        && INCOMING
            .compare_exchange(ptr::null_mut(), handle, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        0
    } else {
        1
    }
}

#[test]
fn adopted_direct_peer_survives_only_its_selected_owner() {
    use std::{
        os::fd::OwnedFd,
        process::{Command, Stdio},
    };
    let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let Some(binary) = std::env::var_os("RPTADV_TEST_ECHO_WORKER") else {
        // Ordinary unit tests still exercise fail-closed adoption and reversal
        // without the separately installed gateway or any network listener.
        let owner = selected(path);
        let host = owner.descriptor();
        unsafe {
            let ops = &*host.managed_echo_provider;
            assert_eq!(ops.begin.unwrap()(host.context, 0, 1), 0);
            config(5198, |r| {
                assert_eq!(ops.row.unwrap()(host.context, 1, r), 0)
            });
            for (number, expected) in [(1, -1), (3, 0), (4, 0)] {
                assert_eq!(
                    poll(|| ops.step.unwrap()(host.context, 1, number)),
                    expected
                );
            }
        }
        assert!(observe(host).is_none());
        shutdown(host);
        return;
    };
    let parent = std::env::var("RPTADV_TEST_PARENT_NETNS").unwrap();
    assert!(parent.starts_with("net:[") && parent.ends_with(']'));
    assert_ne!(
        std::fs::read_link("/proc/self/ns/net")
            .unwrap()
            .to_str()
            .unwrap(),
        parent
    );
    let interfaces = std::fs::read_to_string("/proc/net/dev").unwrap();
    assert_eq!(
        interfaces
            .lines()
            .filter_map(|line| line.split_once(':').map(|(n, _)| n.trim()))
            .collect::<Vec<_>>(),
        ["lo"]
    );
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let accept = std::thread::spawn(move || {
        for _ in 0..2 {
            let (socket, _) = listener.accept().unwrap();
            let child = Command::new(&binary)
                .arg(std::env::var_os("RPTADV_TEST_USER").unwrap())
                .arg(std::env::var_os("RPT_ADVANCED_LIBDIR").unwrap())
                .stdin(Stdio::from(OwnedFd::from(socket)))
                .spawn()
                .unwrap();
            tx.send(child).unwrap();
        }
    });
    let owner = selecting(path.clone(), claim);
    let host = owner.descriptor();
    adopt(
        host,
        std::env::var("RPTADV_TEST_AUDIO_PORT")
            .unwrap()
            .parse()
            .unwrap(),
        false,
    );
    let mut old: *mut c_void = ptr::null_mut();
    for crash in [true, false] {
        let mut process = rx.recv_timeout(Duration::from_secs(8)).unwrap();
        assert_eq!(poll(|| i32::from(observe(host).is_none())), 0);
        if !old.is_null() {
            assert_eq!(
                info(host, old),
                -1,
                "revoked peer must remain unusable after rejoin"
            );
            unsafe { host.peer_destroy.unwrap()(host.context, old) };
        }
        let peer = dial(host, "EchoLink/123456");
        if !crash {
            let other = dial(host, "EchoLink/654321");
            assert_eq!(poll(|| i32::from(!echo_connected(other))), 0);
            assert_eq!(info(host, peer), 0);
            unsafe { host.peer_destroy.unwrap()(host.context, other) };
        }
        exchange(host, peer, !crash);
        if crash {
            process.kill().unwrap();
            assert!(!process.wait().unwrap().success());
            assert_eq!(poll(|| i32::from(info(host, peer) == 0)), 0);
            assert_eq!(
                final_cause(host, peer),
                0,
                "do not infer a native reason after abrupt loss"
            );
            old = peer;
        } else {
            std::fs::write(std::env::temp_dir().join("station-bye"), []).unwrap();
            assert_eq!(poll(|| i32::from(info(host, peer) == 0)), 0);
            assert_eq!(poll(|| i32::from(final_cause(host, peer) != 2)), 0);
            unsafe { host.peer_destroy.unwrap()(host.context, peer) };
            std::fs::write(std::env::temp_dir().join("station-ready"), []).unwrap();
            assert_eq!(
                poll(|| i32::from(INCOMING.load(Ordering::Acquire).is_null())),
                0
            );
            let peer = INCOMING.swap(ptr::null_mut(), Ordering::AcqRel);
            exchange(host, peer, true);
            unsafe { host.peer_destroy.unwrap()(host.context, peer) };
            shutdown(host);
            assert!(process.wait().unwrap().success());
        }
    }
    accept.join().unwrap();
    std::fs::remove_file(path).unwrap();
}

fn echo_connected(handle: *const std::ffi::c_void) -> bool {
    matches!(
        unsafe { handle.cast::<PeerHandle>().as_ref() },
        Some(PeerHandle::Echo(peer)) if peer.state() == 1
    )
}

//! Echo handles use provider metadata and never enter IAX-only callbacks.
use super::*;
use crate::abi as host_abi;
#[path = "../../../peer-support/tests/support/host_records.rs"]
mod host_records;

#[path = "../../../peer-support/tests/support/peer_metadata.rs"]
mod peer_metadata;

/// Lend an allocated provider peer while the fixture and its owner remain live.
pub(crate) fn with_fixture_echo_peer(check: impl FnOnce(*mut c_void)) {
    echo_gateway::with_attached_fixture(None, |peer| {
        let mut handle = Box::new(PeerHandle::Echo(peer));
        check(ptr::from_mut(handle.as_mut()).cast());
    });
}

#[test]
fn peer_metadata_writes_only_the_supported_caller_prefix_for_both_protocols() {
    let owner = HostServicesOwner::new(None).unwrap();
    echo_gateway::with_attached_fixture(None, |echo| {
        let handles = [
            owner.peer_handle(
                crate::iax::tests::peer_for_host_callback(0, false, false),
                "1000",
                "2000",
            ),
            Box::into_raw(Box::new(PeerHandle::Echo(echo))).cast(),
        ];
        let context = owner.descriptor().context;
        for (index, handle) in handles.into_iter().enumerate() {
            peer_metadata::check(
                std::mem::offset_of!(host_abi::rptadv_peer_info_v1, provider_account),
                size_of::<host_abi::rptadv_peer_info_v1>(),
                |output| unsafe {
                    let output = output.cast::<host_abi::rptadv_peer_info_v1>();
                    let result = peer_info(context, handle, output);
                    if result == 0 {
                        let info = &*output;
                        assert_eq!(info.protocol, index as u32 + 1);
                        assert_eq!(
                            (
                                info.capabilities,
                                info.account_generation,
                                info.qso_generation
                            ),
                            if index == 0 { (12, 0, 0) } else { (23, 4, 9) }
                        );
                        assert_eq!(
                            std::str::from_utf8(std::slice::from_raw_parts(
                                info.remote.data,
                                info.remote.length
                            ))
                            .unwrap(),
                            if index == 0 { "2000" } else { "4294967295" }
                        );
                        if info.struct_size as usize == size_of::<host_abi::rptadv_peer_info_v1>() {
                            assert!(info.provider_account.data.is_null());
                            assert_eq!(info.provider_account.length, 0);
                        }
                    }
                    result
                },
            );
            assert_eq!(unsafe { peer_info(context, handle, ptr::null_mut()) }, -1);
            let mut info: host_abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
            info.struct_size = size_of::<host_abi::rptadv_peer_info_v1>() as u32;
            info.abi_version = 1;
            assert_eq!(unsafe { peer_info(ptr::null_mut(), handle, &mut info) }, -1);
            assert_eq!(unsafe { peer_info(context, ptr::null(), &mut info) }, -1);
            owner.destroy_peer(handle);
        }
    });
}

fn wait_echo_step(mut step: impl FnMut() -> i32) -> i32 {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let code = step();
        if code != 1 {
            return code;
        }
        assert!(std::time::Instant::now() < until);
        std::thread::yield_now();
    }
}

#[test]
fn managed_echo_without_accounts_confirms_configuration_and_quiesces_without_a_worker() {
    unsafe extern "C" fn incoming(_: *const abi::rptadv_incoming_peer_v1, _: *mut c_void) -> i32 {
        1
    }

    let mut owner = HostServicesOwner::new(None).unwrap();
    let uninstalled = HostServicesOwner::new(None).unwrap();
    owner
        .install_echo_gateway(echo_gateway::Gateway::systemd().unwrap(), incoming)
        .unwrap();
    let context = owner.descriptor().context;
    let operations = unsafe { &*owner.descriptor().managed_echo_provider };
    let row: abi::rptadv_managed_echo_row_v1 = unsafe { std::mem::zeroed() };
    let id = [1u8; 16];
    for absent in [ptr::null_mut(), uninstalled.descriptor().context] {
        let mut out: abi::rptadv_managed_echo_status_v1 = unsafe { std::mem::zeroed() };
        out.struct_size = size_of_val(&out) as u32;
        out.abi_version = 1;
        out.generation = u64::MAX;
        // SAFETY: Context is null or belongs to the live host. All records are fully allocated.
        unsafe {
            assert_eq!(operations.begin.unwrap()(absent, 0, 1), -1);
            assert_eq!(operations.row.unwrap()(absent, 1, &row), -1);
            assert_eq!(operations.step.unwrap()(absent, 1, 1), -1);
            assert_eq!(operations.shutdown.unwrap()(absent), -1);
            assert_eq!(
                operations.observe.unwrap()(absent, id.as_ptr(), id.as_ptr(), 1, &mut out),
                -1
            );
        }
        assert_eq!(out.generation, u64::MAX);
    }

    // SAFETY: the host retains its frontend and control descriptor until after shutdown.
    unsafe {
        assert_eq!(operations.begin.unwrap()(context, 0, 1), 0);
        for phase in [1, 2, 4] {
            assert_eq!(
                wait_echo_step(|| operations.step.unwrap()(context, 1, phase)),
                0,
                "empty account selection must settle phase {phase}"
            );
        }
        assert_eq!(wait_echo_step(|| operations.shutdown.unwrap()(context)), 0);
        assert_eq!(operations.shutdown.unwrap()(context), 0);
    }
}

#[test]
fn echo_registration_withdrawal_closes_authority_and_joins_before_reuse() {
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    struct Withdrawal<'a> {
        host: &'a host_abi::rptadv_host_services_v11,
        calls: AtomicUsize,
        result: AtomicI32,
    }
    unsafe extern "C" fn deny(_: *const abi::rptadv_incoming_peer_v1, _: *mut c_void) -> i32 {
        1
    }
    unsafe extern "C" fn withdraw(raw: *mut c_void) -> i32 {
        let probe = unsafe { &*raw.cast::<Withdrawal<'_>>() };
        let operations = unsafe { &*probe.host.managed_echo_provider };
        let result = unsafe { operations.shutdown.unwrap()(probe.host.context) };
        probe.result.store(result, Ordering::Relaxed);
        probe.calls.fetch_add(1, Ordering::Release);
        1
    }

    let mut host = HostServicesOwner::new(None).unwrap();
    host.install_echo_gateway(echo_gateway::Gateway::systemd().unwrap(), deny)
        .unwrap();
    let table = host.descriptor();
    let probe = Withdrawal {
        host: table,
        calls: AtomicUsize::new(0),
        result: AtomicI32::new(-1),
    };
    with_fixture_echo_peer(|peer| {
        let read = |info| unsafe { table.peer_info.unwrap()(table.context, peer, info) };
        let mut info: host_abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
        info.struct_size = size_of_val(&info) as u32;
        info.abi_version = 1;
        assert_eq!(read(&mut info), 0);
        let attach = |output| unsafe {
            table.peer_step_attach.unwrap()(
                table.context,
                peer,
                Some(withdraw),
                ptr::from_ref(&probe).cast_mut().cast(),
                output,
            )
        };
        let mut token = ptr::null_mut();
        match attach(&mut token) {
            0 => {
                assert!(!token.is_null());
                assert_eq!(
                    wait_echo_step(|| i32::from(probe.calls.load(Ordering::Acquire) == 0)),
                    0
                );
                unsafe { table.peer_step_detach.unwrap()(table.context, token) };
            }
            -1 => assert!(token.is_null()),
            other => panic!("unexpected attach result {other}"),
        }
        assert_eq!(probe.calls.load(Ordering::Acquire), 1);
        assert!(matches!(probe.result.load(Ordering::Relaxed), 0 | 1));
        assert_eq!(read(&mut info), -1);
        token = ptr::dangling_mut();
        assert_eq!(attach(&mut token), -1);
        assert!(token.is_null());
        assert_eq!(probe.calls.load(Ordering::Relaxed), 1);
    });
}

#[test]
fn echo_media_dispatch_rejects_invalid_record_prefixes_and_spans() {
    let host = HostServicesOwner::new(None).unwrap();
    with_fixture_echo_peer(|peer| {
        // SAFETY: the fixture lends allocated records, a live host, and a negotiated peer.
        unsafe { host_records::rejected_records(host.descriptor().context, peer) }
    });
}

#[test]
fn rejected_incoming_echo_releases_the_unconsumed_wrapper() {
    static REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    unsafe extern "C" fn refuse(_: *const abi::rptadv_incoming_peer_v1, _: *mut c_void) -> i32 {
        REFUSED.store(true, std::sync::atomic::Ordering::Relaxed);
        1
    }

    echo_gateway::with_attached_fixture(Some("127.0.0.1:5198".parse().unwrap()), |peer| {
        // SAFETY: the fixture retains the negotiated PCM worker, and the callback refuses the wrapper.
        unsafe { incoming_claimed(refuse, peer) };
        assert!(REFUSED.load(std::sync::atomic::Ordering::Relaxed));
    });
}

#[test]
fn echo_registration_requires_the_owning_host_context() {
    unsafe extern "C" fn idle_step(_: *mut c_void) -> i32 {
        0
    }

    with_fixture_echo_peer(|peer| {
        let mut registration = ptr::dangling_mut();
        // SAFETY: the fixture lends a valid peer. No callback may be registered without its host.
        assert_eq!(
            unsafe {
                peer_step_attach(
                    ptr::null_mut(),
                    peer,
                    Some(idle_step),
                    ptr::null_mut(),
                    &mut registration,
                )
            },
            -1
        );
        assert!(registration.is_null());
    });
}

#[test]
fn echo_handles_never_enter_iax_only_callbacks() {
    echo_gateway::with_attached_fixture(None, |peer| {
        let local = peer.local.clone();
        let handle = Box::into_raw(Box::new(PeerHandle::Echo(peer))).cast();
        let host = HostServicesOwner::new(None).unwrap();
        let context = host.descriptor().context;
        let mut info: abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
        info.struct_size = size_of::<abi::rptadv_peer_info_v1>() as u32;
        info.abi_version = 1;
        unsafe {
            assert_eq!(peer_info(context, handle, &mut info), 0);
            assert_eq!(
                (
                    info.protocol,
                    info.capabilities,
                    info.account_generation,
                    info.qso_generation
                ),
                (2, 23, 4, 9)
            );
            assert_eq!(
                input(info.remote.data.cast(), info.remote.length),
                Some("4294967295")
            );
            assert_eq!(
                input(info.local.data.cast(), info.local.length),
                Some(local.as_str())
            );
            assert_eq!(
                input(info.callsign.data.cast(), info.callsign.length),
                Some("W1XYZ-R")
            );
            assert_eq!(peer_rate(context, handle), 8000);
            assert_eq!(peer_ready(context, handle), -1);
            assert!(peer_codec_name(handle).is_none());
            assert_eq!(peer_send_digit(context, handle, b'5'), -1);
            assert_eq!(peer_read(context, handle, None, ptr::null_mut()), -1);
            peer_destroy(context, handle);
        }
    });
}

#[test]
fn orderly_echo_shutdown_refuses_new_callbacks_after_normal_registration_retirement() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    unsafe extern "C" fn deny(_: *const abi::rptadv_incoming_peer_v1, _: *mut c_void) -> i32 {
        1
    }
    unsafe extern "C" fn tick(raw: *mut c_void) -> i32 {
        unsafe { &*raw.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Release);
        0
    }

    let mut host = HostServicesOwner::new(None).unwrap();
    host.install_echo_gateway(echo_gateway::Gateway::systemd().unwrap(), deny)
        .unwrap();
    let table = host.descriptor();
    let operations = unsafe { &*table.managed_echo_provider };
    // An empty local account selection is a legitimate, inactive station.
    // Neither the management phases nor the attached local PCM fixture
    // require contacting a directory or operating a real radio.
    unsafe {
        assert_eq!(operations.begin.unwrap()(table.context, 0, 1), 0);
        for phase in [1, 2, 4] {
            assert_eq!(
                wait_echo_step(|| operations.step.unwrap()(table.context, 1, phase)),
                0
            );
        }
    }
    with_fixture_echo_peer(|peer| {
        let calls = AtomicUsize::new(0);
        let attach = |token| unsafe {
            table.peer_step_attach.unwrap()(
                table.context,
                peer,
                Some(tick),
                ptr::from_ref(&calls).cast_mut().cast(),
                token,
            )
        };
        let mut info: host_abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
        info.struct_size = size_of_val(&info) as u32;
        info.abi_version = 1;
        assert_eq!(
            unsafe { table.peer_info.unwrap()(table.context, peer, &mut info) },
            0
        );

        let mut token = ptr::null_mut();
        assert_eq!(attach(&mut token), 0);
        assert!(!token.is_null());
        assert_eq!(
            wait_echo_step(|| i32::from(calls.load(Ordering::Acquire) == 0)),
            0
        );
        // SAFETY: stop and detach consume the live registration before calls is dropped.
        unsafe {
            table.peer_step_stop.unwrap()(table.context, token);
            table.peer_step_detach.unwrap()(table.context, token);
        }
        let retired_calls = calls.load(Ordering::Acquire);
        assert!(retired_calls > 0);
        // Unlike a reentrant shutdown from a tick callback, the ordinary
        // Product shutdown occurs after the previous callback has retired.
        assert_eq!(
            wait_echo_step(|| unsafe { operations.shutdown.unwrap()(table.context) }),
            0
        );
        assert_eq!(
            unsafe { table.peer_info.unwrap()(table.context, peer, &mut info) },
            -1
        );
        token = ptr::null_mut();
        assert_eq!(attach(&mut token), -1);
        assert!(token.is_null());
        assert_eq!(calls.load(Ordering::Acquire), retired_calls);
    });
}

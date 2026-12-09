//! Echo handles use provider metadata and never enter IAX-only callbacks.
use super::*;
use rptadv_peer_support::echolink::{abi as echo, host::Provider};
#[path = "../../../peer-support/tests/support/mod.rs"]
pub(crate) mod support;
use crate::abi as host_abi;
#[path = "../../../peer-support/tests/support/host_media.rs"]
mod media;

#[path = "../../../peer-support/tests/support/host_accounts.rs"]
mod accounts;

#[path = "../../../peer-support/tests/support/peer_metadata.rs"]
mod peer_metadata;

/// Lend an allocated provider peer while the fixture and its owner remain live.
pub(crate) fn with_fixture_echo_peer(check: impl FnOnce(*mut c_void)) {
    let fixture = support::Fixture::new("network");
    let mut peer = Box::new(PeerHandle::Echo(fixture.peer()));
    check(ptr::from_mut(peer.as_mut()).cast());
}

#[test]
fn peer_metadata_writes_only_the_supported_caller_prefix_for_both_protocols() {
    let owner = HostServicesOwner::new(None).unwrap();
    let fixture = support::Fixture::new("network");
    let handles = [
        owner.peer_handle(
            crate::iax::tests::peer_for_host_callback(0, false, false),
            "1000",
            "2000",
        ),
        Box::into_raw(Box::new(PeerHandle::Echo(fixture.peer()))).cast(),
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
}

#[test]
fn echo_accounts_prepare_before_activation_and_dial_from_the_stable_context() {
    const CHILD: &str = "RPTADV_TEST_STANDALONE_MANAGED_ECHO";
    if let Ok(scenario) = std::env::var(CHILD) {
        let mut owner = HostServicesOwner::new(None).unwrap();
        const LOCAL: &str = "01010101-0101-0101-0101-010101010101";
        unsafe extern "C" fn capture_line(
            context: *mut c_void,
            text: *const c_char,
            length: usize,
        ) {
            // SAFETY: the synchronous callback borrows the line and this test's output vector.
            let output = unsafe { &mut *context.cast::<Vec<String>>() };
            let bytes = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), length) };
            output.push(String::from_utf8_lossy(bytes).into_owned());
        }
        let read_status = |services: &abi::rptadv_host_services_v11, local: &str| {
            let mut lines = Vec::<String>::new();
            let result = unsafe {
                services.echo_account_status.unwrap()(
                    services.context,
                    local.as_ptr().cast(),
                    local.len(),
                    Some(capture_line),
                    ptr::from_mut(&mut lines).cast(),
                )
            };
            (result, lines)
        };
        assert_eq!(read_status(owner.descriptor(), LOCAL), (0, Vec::new()));
        let table = owner.descriptor();
        // SAFETY: the missing sink must be rejected before any callback access.
        assert_eq!(
            unsafe {
                table.echo_account_status.unwrap()(
                    table.context,
                    LOCAL.as_ptr().cast(),
                    LOCAL.len(),
                    None,
                    ptr::null_mut(),
                )
            },
            -1
        );

        use std::sync::atomic::{AtomicUsize, Ordering};
        static INCOMING_CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn incoming(
            _: *const abi::rptadv_incoming_peer_v1,
            _: *mut c_void,
        ) -> i32 {
            INCOMING_CALLS.fetch_add(1, Ordering::Release);
            1
        }
        let control = rptadv_control_standalone_adapter::rptadv_control_standalone_descriptor_v1();
        owner.context.managed_echo =
            Some(managed_echo::Frontend::new(control.cast(), incoming, None));
        owner.descriptor.managed_echo_provider = &managed_echo::OPERATIONS;
        let exercise_recovery = scenario == "replacement-stop";
        accounts::check(owner.descriptor(), 7, true, exercise_recovery, || {
            INCOMING_CALLS.load(Ordering::Acquire)
        });
        let read = || read_status(owner.descriptor(), LOCAL);
        if exercise_recovery {
            assert_eq!(read(), (0, Vec::new()));
            assert_eq!(
                wait_echo_step(|| unsafe {
                    managed_echo::OPERATIONS.shutdown.unwrap()(owner.descriptor.context)
                }),
                0
            );
            assert_eq!(read(), (0, Vec::new()));
            return;
        }
        let (result, lines) = read();
        assert_eq!(result, 0);
        let [line] = lines.as_slice() else {
            panic!("one diagnostic line per selected account, got {lines:?}");
        };
        assert!(line.starts_with(&format!("echo-account local={LOCAL} ")));
        assert!(line.contains(" node=7 generation=4 state=online transport=direct "));
        assert!(line.contains(" directory-failures=7 "));
        let unknown = "09090909-0909-0909-0909-090909090909";
        assert_eq!(read_status(owner.descriptor(), unknown), (0, Vec::new()));

        let fixture = unsafe { libloading::Library::new("librptadv_echolink.so.1") }.unwrap();
        let set_fault =
            unsafe { fixture.get::<unsafe extern "C" fn(usize)>(b"fixture_record_fault\0") }
                .unwrap();
        for fault in [39, 40, 41] {
            unsafe { set_fault(fault) };
            assert_eq!(read(), (-1, Vec::new()), "provider observation {fault}");
        }
        unsafe { set_fault(0) };
        let report_state = unsafe {
            fixture.get::<unsafe extern "C" fn(u32, u64, u64)>(b"fixture_account_event\0")
        }
        .unwrap();
        unsafe { report_state(3, 4, 4) };
        let (result, retrying) = read();
        assert_eq!(result, 0);
        assert!(retrying[0].contains(" generation=4 state=retrying "));
        for (state, generation) in [(4, 4), (2, 0), (2, 5)] {
            unsafe { report_state(state, generation, 4) };
            assert_eq!(
                read(),
                (-1, Vec::new()),
                "state {state}, generation {generation}"
            );
        }
        unsafe { report_state(2, 4, 4) };
        assert_eq!(read(), (0, lines));

        let native_accounts =
            unsafe { fixture.get::<unsafe extern "C" fn() -> usize>(b"fixture_accounts\0") }
                .unwrap();
        let native_contexts =
            unsafe { fixture.get::<unsafe extern "C" fn() -> usize>(b"fixture_contexts\0") }
                .unwrap();
        assert_eq!(unsafe { (native_accounts(), native_contexts()) }, (2, 1));
        match scenario.as_str() {
            "attach" => check_attach_withdrawal(owner.descriptor(), LOCAL),
            "apply" | "reverse" => {
                // Attempt 9 is a staged live edit of the observed generation 4 account.
                let phase = |phase| {
                    wait_echo_step(|| unsafe {
                        managed_echo::OPERATIONS.step.unwrap()(owner.descriptor.context, 9, phase)
                    })
                };
                let exchange = if scenario == "reverse" {
                    assert_eq!(phase(1), 0);
                    3
                } else {
                    1
                };
                unsafe { report_state(2, 5, 5) };
                assert_eq!(phase(exchange), -1);
                assert_eq!(phase(3), -1, "the old generation cannot confirm reversal");
                assert_eq!(phase(2), -1, "an uncertain exchange cannot publish");
                assert_eq!(phase(4), -1, "the uncertain attempt retains its owners");
                assert_eq!(read(), (0, Vec::new()));
                assert_eq!(unsafe { (native_accounts(), native_contexts()) }, (2, 1));
            }
            "shutdown-during-apply" => {
                // Keep the provider exchange full until shutdown cancels the pending edit.
                unsafe { set_fault(81) };
                assert_eq!(
                    unsafe {
                        managed_echo::OPERATIONS.step.unwrap()(owner.descriptor.context, 9, 1)
                    },
                    1
                );
            }
            other => panic!("unknown child scenario {other}"),
        }
        assert_eq!(
            wait_echo_step(|| unsafe {
                managed_echo::OPERATIONS.shutdown.unwrap()(owner.descriptor.context)
            }),
            0
        );
        if scenario == "shutdown-during-apply" {
            let pending = unsafe {
                fixture.get::<unsafe extern "C" fn() -> usize>(b"fixture_pending_exchanges\0")
            }
            .unwrap();
            unsafe { set_fault(0) };
            assert!(unsafe { pending() } > 0);
        }
        assert_eq!(unsafe { (native_accounts(), native_contexts()) }, (0, 0));
        assert_eq!(read(), (0, Vec::new()));
        assert_eq!(
            unsafe { managed_echo::OPERATIONS.shutdown.unwrap()(owner.descriptor.context) },
            0
        );
        assert_eq!(
            unsafe { managed_echo::OPERATIONS.begin.unwrap()(owner.descriptor.context, 7, 10) },
            -1
        );
        return;
    }
    let fixture = support::Fixture::new("managed");
    let directory = fixture.0.parent().unwrap();
    std::os::unix::fs::symlink(&fixture.0, directory.join("librptadv_echolink.so.1")).unwrap();
    let mut search = vec![directory.to_owned()];
    search.extend(std::env::split_paths(
        &std::env::var_os("LD_LIBRARY_PATH").unwrap_or_default(),
    ));
    for scenario in [
        "attach",
        "apply",
        "reverse",
        "shutdown-during-apply",
        "replacement-stop",
    ] {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::echo_accounts_prepare_before_activation_and_dial_from_the_stable_context"
                )
                .split_once("::")
                .unwrap()
                .1,
                "--nocapture",
            ])
            .env(CHILD, scenario)
            .env("LD_LIBRARY_PATH", std::env::join_paths(&search).unwrap())
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{scenario}: {}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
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
fn managed_echo_without_accounts_confirms_configuration_and_stops_immediately() {
    unsafe extern "C" fn incoming(_: *const abi::rptadv_incoming_peer_v1, _: *mut c_void) -> i32 {
        1
    }

    let mut owner = HostServicesOwner::new(None).unwrap();
    let context = owner.descriptor().context;
    let operations = &managed_echo::OPERATIONS;
    let row: abi::rptadv_managed_echo_row_v1 = unsafe { std::mem::zeroed() };
    let id = [1u8; 16];
    for absent in [ptr::null_mut(), context] {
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

    let control = rptadv_control_standalone_adapter::rptadv_control_standalone_descriptor_v1();
    owner.context.managed_echo = Some(managed_echo::Frontend::new(control.cast(), incoming, None));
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
        assert_eq!(operations.shutdown.unwrap()(context), 0);
        assert_eq!(operations.shutdown.unwrap()(context), 0);
    }
}

fn check_attach_withdrawal(table: &host_abi::rptadv_host_services_v11, local: &str) {
    use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicUsize, Ordering};

    struct Withdrawal {
        context: AtomicPtr<c_void>,
        calls: AtomicUsize,
        result: AtomicI32,
    }
    unsafe extern "C" fn current(_: *mut c_void) -> u32 {
        1
    }
    unsafe extern "C" fn withdraw(raw: *mut c_void) -> i32 {
        // SAFETY: the probe and host outlive the inline step and registration cleanup.
        let probe = unsafe { &*raw.cast::<Withdrawal>() };
        probe.calls.fetch_add(1, Ordering::Relaxed);
        // The first shutdown step closes admission and starts asynchronous owner
        // retirement. It leaves the attach callback free to return its token.
        let result = unsafe {
            managed_echo::OPERATIONS.shutdown.unwrap()(probe.context.load(Ordering::Relaxed))
        };
        probe.result.store(result, Ordering::Relaxed);
        0
    }

    let target = b"EchoLink/4294967295";
    let mut raw = ptr::null_mut();
    assert_eq!(
        unsafe {
            table.peer_dial.unwrap()(
                table.context,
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
    // SAFETY: the successful dial returned exactly one unique owned peer handle.
    let peer = unsafe { Box::from_raw(raw.cast::<PeerHandle>()) };
    let PeerHandle::Echo(echo) = peer.as_ref() else {
        panic!("expected the selected EchoLink peer");
    };
    let mut info: host_abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
    info.struct_size = size_of_val(&info) as u32;
    info.abi_version = 1;
    let read_peer = |info| unsafe { table.peer_info.unwrap()(table.context, raw, info) };
    assert_eq!(read_peer(&mut info), 0);
    assert_eq!(info.account_generation, 4);

    let probe = Withdrawal {
        context: AtomicPtr::new(table.context),
        calls: AtomicUsize::new(0),
        result: AtomicI32::new(-1),
    };
    let owners = Arc::strong_count(echo);
    let attach = || {
        let mut token = ptr::dangling_mut();
        // SAFETY: the peer, atomic probe and its host remain live throughout attach and detach.
        let result = unsafe {
            table.peer_step_attach.unwrap()(
                table.context,
                raw,
                Some(withdraw),
                ptr::from_ref(&probe).cast_mut().cast(),
                &mut token,
            )
        };
        assert!(token.is_null());
        assert_eq!(result, -1);
    };
    attach();
    assert_eq!(probe.calls.load(Ordering::Relaxed), 1);
    assert_eq!(probe.result.load(Ordering::Relaxed), 1);
    // The staged edit cannot publish once admission starts closing.
    assert_eq!(
        unsafe { managed_echo::OPERATIONS.step.unwrap()(table.context, 9, 2) },
        -1
    );
    assert_eq!(Arc::strong_count(echo), owners);
    assert_eq!(read_peer(&mut info), -1);
    attach();
    assert_eq!(probe.calls.load(Ordering::Relaxed), 1);
    drop(peer);
}

#[test]
fn echo_media_and_registration_dispatch_preserves_the_provider_contract() {
    let host = HostServicesOwner::new(None).unwrap();
    unsafe { media::check(host.descriptor().context) };
}

#[test]
fn rejected_incoming_echo_releases_the_unconsumed_wrapper() {
    unsafe extern "C" fn refuse(_: *const abi::rptadv_incoming_peer_v1, _: *mut c_void) -> i32 {
        1
    }

    let fixture = support::Fixture::new("network");
    let peer = fixture.peer();
    let owners = Arc::strong_count(&peer);
    // SAFETY: the fixture's claimed QSO has an incoming source, and the callback retains no pointer.
    unsafe { incoming_echo(refuse, Arc::clone(&peer)) };
    assert_eq!(Arc::strong_count(&peer), owners);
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
    let fixture = support::Fixture::new("network");
    let library = unsafe { libloading::Library::new(&fixture.0) }.unwrap();
    let provider = unsafe { Provider::load(&fixture.0, &echo::RuntimeConfig::default()) }.unwrap();
    let account = unsafe {
        provider.prepare(
            &echo::AccountConfig {
                enabled: 1,
                local_node: echo::ByteSpan {
                    data: b"524950".as_ptr(),
                    length: 6,
                },
                ..echo::AccountConfig::default()
            },
            &echo::AccountSecrets {
                struct_size: size_of::<echo::AccountSecrets>() as u32,
                abi_version: 1,
                directory_password: echo::ByteSpan::default(),
                proxy_password: echo::ByteSpan::default(),
            },
        )
    }
    .unwrap();
    let create =
        unsafe { library.get::<unsafe extern "C" fn() -> *mut echo::Qso>(b"fixture_peer\0") }
            .unwrap();
    let mut taken = 0;
    let peer = unsafe {
        account.take_pending(&echo::Event {
            struct_size: size_of::<echo::Event>() as u32,
            kind: 1,
            qso: create(),
            generation: 9,
            status: echo::Status::Pending,
            taken: &mut taken,
        })
    }
    .unwrap();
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
            Some("524950")
        );
        assert_eq!(
            input(info.callsign.data.cast(), info.callsign.length),
            Some("W1XYZ-R")
        );
        assert_eq!(peer_rate(context, handle), 8000);
        assert_eq!(peer_ready(context, handle), -1);
        assert_eq!(peer_send_digit(context, handle, b'5'), -1);
        assert_eq!(peer_read(context, handle, None, ptr::null_mut()), -1);
        peer_destroy(context, handle);
    }
}

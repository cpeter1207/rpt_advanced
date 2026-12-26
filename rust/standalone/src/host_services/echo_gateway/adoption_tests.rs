//! Exercise the actual managed callback table. No environment or systemd changes.
use super::*;
use crate::host_services::{HostServicesOwner, abi, echo};
use rptadv_station_ipc::service_uid;
use std::{ffi::c_void, ptr, time::Instant};

pub(super) fn config(port: u16, consume: impl FnOnce(&abi::rptadv_managed_echo_row_v1)) {
    config_with(port, |_| {}, consume)
}
fn config_with(
    port: u16,
    edit: impl FnOnce(&mut echo::AccountConfig),
    consume: impl FnOnce(&abi::rptadv_managed_echo_row_v1),
) {
    let span = |s: &str| echo::ByteSpan {
        data: s.as_ptr(),
        length: s.len(),
    };
    let servers = [span("127.0.0.3")];
    let mut settings = echo::AccountConfig {
        enabled: 1,
        node_number: 716701,
        local_node: span("42"),
        callsign: span("K1ABC-R"),
        station: echo::StationMetadata {
            name: span("Test"),
            location: span("Lab"),
            email: span("test@example.invalid"),
            ..Default::default()
        },
        transport: echo::TransportConfig {
            bind_address: span("127.0.0.1"),
            audio_port: port,
            directory_servers: echo::StringList {
                items: servers.as_ptr(),
                count: servers.len(),
            },
            ..Default::default()
        },
        policy: echo::AccountPolicy {
            max_stations: 20,
            max_pending_handshakes: 20,
            heartbeat_interval_ms: 10000,
            heartbeat_timeout_ms: 100000,
            connect_timeout_ms: 30000,
            directory_timeout_ms: 10000,
            registration_refresh_ms: 300000,
            directory_refresh_ms: 500,
            directory_retry_ms: 20000,
            directory_freshness_ms: 900000,
            announcement: 1,
            telemetry: 3,
            telemetry_dynamic: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    edit(&mut settings);
    let credential = b"fixture-writeonly";
    consume(&abi::rptadv_managed_echo_row_v1 {
        struct_size: size_of::<abi::rptadv_managed_echo_row_v1>() as u32,
        abi_version: 1,
        station_uuid: [1; 16],
        account_uuid: [2; 16],
        credential_version: [3; 16],
        local_label: 42,
        minimum_ms: 40,
        initial_ms: 80,
        maximum_ms: 240,
        role: 1,
        receive_silence_timeout_ms: 680,
        settings: ptr::from_ref(&settings).cast(),
        proxy_credential_version: [0; 16],
        proxy_password: abi::rptadv_peer_bytes_v1 {
            data: ptr::null(),
            length: 0,
        },
        directory_password: abi::rptadv_peer_bytes_v1 {
            data: credential.as_ptr(),
            length: credential.len(),
        },
    })
}

pub(super) fn key() -> Binding {
    Binding {
        port: Uuid::from_bytes([1; 16]),
        account: Uuid::from_bytes([2; 16]),
        version: Uuid::from_bytes([3; 16]),
        proxy_credential_version: None,
        label: 42,
    }
}
fn poll(mut op: impl FnMut() -> i32) -> i32 {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let result = op();
        if result != 1 {
            return result;
        }
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(2));
    }
}
pub(super) unsafe extern "C" fn deny(
    _: *const abi::rptadv_incoming_peer_v1,
    _: *mut c_void,
) -> i32 {
    1
}
fn selected(path: PathBuf) -> HostServicesOwner {
    selecting(path, deny)
}
fn selecting(path: PathBuf, entry: super::adoption::Entry) -> HostServicesOwner {
    let mut gateway = Gateway::systemd().unwrap();
    gateway.path = path;
    gateway.uid = service_uid();
    gateway.pid = std::process::id() as i32;
    let mut owner = HostServicesOwner::new(None).unwrap();
    owner.install_echo_gateway(gateway, entry).unwrap();
    owner
}
fn adopt(host: &abi::rptadv_host_services_v11, port: u16, finish_while_publishing: bool) {
    // SAFETY: every span and host owner is live through the synchronous callback.
    unsafe {
        let f = &*host.managed_echo_provider;
        assert_eq!(f.abi_version, 2);
        let begin = f.begin.unwrap();
        assert_eq!(begin(host.context, 1, 1), -1);
        assert_eq!(begin(host.context, 0, 1), 0);
        assert_eq!(begin(host.context, 0, 2), -1);
        let submit = f.row.unwrap();
        assert_eq!(submit(host.context, 1, ptr::null()), -1);
        config(port, |row| {
            assert_eq!(submit(host.context, 2, row), -1);
            assert_eq!(submit(host.context, 1, row), 0);
        });
        let step = f.step.unwrap();
        for phase in [1, 2, 4] {
            if phase == 2 && finish_while_publishing {
                assert_eq!(step(host.context, 1, phase), 1);
                continue;
            }
            assert_eq!(poll(|| step(host.context, 1, phase)), 0, "phase {phase}");
        }
        assert_eq!(begin(host.context, 0, 2), -1);
    }
}

fn observe(host: &abi::rptadv_host_services_v11) -> Option<u64> {
    let mut out: abi::rptadv_managed_echo_status_v1 = unsafe { std::mem::zeroed() };
    out.struct_size = size_of_val(&out) as u32;
    out.abi_version = 1;
    let key = key();
    let check = |label, out: &mut _| unsafe {
        (*host.managed_echo_provider).observe.unwrap()(
            host.context,
            key.port.as_bytes().as_ptr(),
            key.account.as_bytes().as_ptr(),
            label,
            out,
        )
    };
    assert_eq!(check(41, &mut out), -1);
    (check(42, &mut out) == 0 && out.registered == 1 && out.fresh == 1).then_some(out.generation)
}

fn shutdown(host: &abi::rptadv_host_services_v11) {
    assert_eq!(
        poll(|| unsafe { (*host.managed_echo_provider).shutdown.unwrap()(host.context) }),
        0
    );
    assert_eq!(observe(host), None);
}

#[test]
fn adoption_recovers_only_the_published_selection_after_loss() {
    exercise_recovery(false);
}

#[test]
fn finishing_a_pending_publish_keeps_the_same_basis_after_a_stalled_worker() {
    exercise_recovery(true);
}

fn describe(local: &str, host: &abi::rptadv_host_services_v11) -> Vec<String> {
    unsafe extern "C" fn collect(context: *mut c_void, line: *const std::ffi::c_char, len: usize) {
        let line = unsafe { std::slice::from_raw_parts(line.cast::<u8>(), len) };
        let out = unsafe { &mut *context.cast::<Vec<String>>() };
        out.push(std::str::from_utf8(line).unwrap().to_string());
    }
    let mut lines: Vec<String> = Vec::new();
    assert_eq!(
        unsafe {
            host.echo_account_status.unwrap()(
                host.context,
                local.as_ptr().cast(),
                local.len(),
                Some(collect),
                ptr::from_mut(&mut lines).cast(),
            )
        },
        0
    );
    lines
}

fn exercise_recovery(stall: bool) {
    let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let agent = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let listener = tokio::net::UnixListener::from_std(listener).unwrap();
                let mut station = None;
                for generation in [1, 2] {
                    let mut ch = super::tests::accept(&listener, Uuid::new_v4()).await;
                    let mut sequence = 0;
                    loop {
                        let frame = ch.receive_bytes().await.unwrap();
                        let (request, password) = rptadv_echo_ipc::decode(&frame).unwrap();
                        let grant = request.grant;
                        sequence += 1;
                        assert_eq!(sequence, grant.sequence);
                        assert_eq!(*station.get_or_insert(grant.station), grant.station);
                        let mut observation = None;
                        let mut done = false;
                        match request.op {
                            Operation::Begin {
                                basis: 0,
                                attempt: 1,
                            } => assert_eq!(sequence, 1),
                            Operation::Row {
                                key: k,
                                role: 1,
                                attempt: 1,
                                settings,
                                jitter,
                            } => {
                                assert!(k == key());
                                assert_eq!(settings.callsign, "K1ABC-R");
                                assert_eq!(settings.receive_silence_timeout_ms.get(), 680);
                                assert_eq!(settings.directory_servers, ["127.0.0.3"]);
                                assert_eq!(jitter, [40, 80, 240]);
                                assert_eq!(
                                    password.directory.as_deref().unwrap().as_slice(),
                                    b"fixture-writeonly"
                                );
                            }
                            Operation::Step { attempt: 1, phase } => {
                                assert_eq!(phase, [1, 2, 4][sequence as usize - 3])
                            }
                            Operation::Observe(k) => {
                                assert!(k == key());
                                if generation == 1 && sequence > 6 {
                                    if stall {
                                        tokio::time::sleep(Duration::from_millis(2200)).await;
                                    }
                                    break;
                                }
                                observation = Some(rptadv_echo_ipc::Observation {
                                    text: None,
                                    native: Some(
                                        serde_json::to_value(echo::AccountObservation {
                                            struct_size: size_of::<echo::AccountObservation>()
                                                as u32,
                                            abi_version: 1,
                                            state: 2,
                                            node_number: 716701,
                                            registered: 1,
                                            fresh: 1,
                                            available: 1,
                                            generation,
                                            directory_failures: 7,
                                            ..Default::default()
                                        })
                                        .unwrap(),
                                    ),
                                    generation,
                                    state: 2,
                                    registered: true,
                                    fresh: true,
                                    available: true,
                                    endpoint: None,
                                    connected: None,
                                    finish: None,
                                });
                            }
                            Operation::Listen {
                                key: k,
                                generation: g,
                                endpoint,
                                expires,
                            } => {
                                assert!(k == key() && g == generation);
                                ch.send(&rptadv_echo_ipc::Proposal {
                                    grant,
                                    call: Call {
                                        key: k,
                                        generation,
                                        endpoint,
                                        expires,
                                        remote: 0,
                                        inbound: true,
                                    },
                                    peer: None,
                                })
                                .await
                                .unwrap();
                                continue;
                            }
                            Operation::Withdraw => done = true,
                            _ => panic!(),
                        }
                        ch.send(&Reply {
                            grant,
                            status: if observation.is_some() {
                                Status::Observed
                            } else {
                                Status::Accepted
                            },
                            observation,
                        })
                        .await
                        .unwrap();
                        if done {
                            return;
                        }
                    }
                }
                panic!("new process did not receive withdrawal");
            })
    });
    let owner = selected(path.clone());
    let host = owner.descriptor();
    let local = key().port.to_string();
    assert!(describe(&local, host).is_empty());
    adopt(host, 5198, stall);
    for expected in [1, 2] {
        if expected == 2 {
            assert_eq!(poll(|| i32::from(observe(host).is_some())), 0);
        }
        assert_eq!(
            poll(|| if observe(host) == Some(expected) {
                0
            } else {
                1
            }),
            0
        );
    }
    let lines = describe(&local, host);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains(" node=716701 generation=2 state=online transport=direct "));
    assert!(lines[0].contains(" directory-failures=7 "));
    assert!(describe(&Uuid::nil().to_string(), host).is_empty());
    shutdown(host);
    assert!(describe(&local, host).is_empty());
    agent.join().unwrap();
    std::fs::remove_file(path).unwrap();
}
#[path = "paired_tests.rs"]
mod paired_tests;

#[test]
fn lost_apply_or_inverse_cannot_confirm_rollback_publish_or_finish() {
    // The fixture closes only after reading the exact operation. This
    // distinguishes an unknown remote decision from a matching refusal.
    for lost_phase in [1, 3] {
        let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let worker = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let listener = tokio::net::UnixListener::from_std(listener).unwrap();
                    let mut channel = super::tests::accept(&listener, Uuid::new_v4()).await;
                    let mut sequence = 0;
                    loop {
                        let frame = channel.receive_bytes().await.unwrap();
                        let (request, _) = rptadv_echo_ipc::decode(&frame).unwrap();
                        sequence += 1;
                        assert_eq!(sequence, request.grant.sequence);
                        match request.op {
                            Operation::Begin {
                                basis: 0,
                                attempt: 1,
                            } => assert_eq!(sequence, 1),
                            Operation::Row {
                                attempt: 1,
                                role: 1,
                                ..
                            } => assert_eq!(sequence, 2),
                            Operation::Step { attempt: 1, phase } if phase == lost_phase => break,
                            Operation::Step {
                                attempt: 1,
                                phase: 1,
                            } => assert_eq!(lost_phase, 3),
                            _ => panic!("unexpected transaction phase"),
                        }
                        channel
                            .send(&Reply {
                                grant: request.grant,
                                status: Status::Accepted,
                                observation: None,
                            })
                            .await
                            .unwrap();
                    }
                })
        });
        let owner = selected(path.clone());
        let host = owner.descriptor();
        unsafe {
            let operations = &*host.managed_echo_provider;
            let begin = operations.begin.unwrap();
            let row = operations.row.unwrap();
            let step = operations.step.unwrap();
            assert_eq!(begin(host.context, 0, 1), 0);
            config(5198, |r| assert_eq!(row(host.context, 1, r), 0));
            if lost_phase == 3 {
                assert_eq!(poll(|| step(host.context, 1, 1)), 0);
            }
            assert_eq!(poll(|| step(host.context, 1, lost_phase)), -1);
            for phase in [3, 2, 4] {
                assert_eq!(poll(|| step(host.context, 1, phase)), -1);
            }
            assert_eq!(begin(host.context, 0, 2), -1);
        }
        assert!(observe(host).is_none());
        shutdown(host);
        worker.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn shutdown_closes_the_station_gate_while_an_apply_is_waiting() {
    let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (pending, awaiting) = std::sync::mpsc::channel();
    let (release, waiting) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::UnixListener::from_std(listener).unwrap();
                let mut channel = super::tests::accept(&listener, Uuid::new_v4()).await;
                for sequence in 1..=3 {
                    let frame = channel.receive_bytes().await.unwrap();
                    let (request, _) = rptadv_echo_ipc::decode(&frame).unwrap();
                    assert_eq!(request.grant.sequence, sequence);
                    if sequence == 3 {
                        assert!(matches!(
                            request.op,
                            Operation::Step {
                                attempt: 1,
                                phase: 1
                            }
                        ));
                        pending.send(()).unwrap();
                        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
                        return;
                    }
                    channel
                        .send(&Reply {
                            grant: request.grant,
                            status: Status::Accepted,
                            observation: None,
                        })
                        .await
                        .unwrap();
                }
            })
    });
    let owner = selected(path.clone());
    let host = owner.descriptor();
    unsafe {
        let operations = &*host.managed_echo_provider;
        let begin = operations.begin.unwrap();
        let row = operations.row.unwrap();
        let step = operations.step.unwrap();
        let stop = operations.shutdown.unwrap();
        assert_eq!(begin(host.context, 0, 1), 0);
        config(5198, |r| assert_eq!(row(host.context, 1, r), 0));
        assert_eq!(step(host.context, 1, 1), 1);
        awaiting.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(stop(host.context), 1);
        assert_eq!(step(host.context, 1, 2), -1);
        assert_eq!(begin(host.context, 0, 2), -1);
    }
    assert!(observe(host).is_none());
    release.send(()).unwrap();
    shutdown(host);
    worker.join().unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn direct_account_capture_rejects_incomplete_or_mismatched_selections() {
    use super::account::capture;

    config(5198, |row| {
        let mut cases = [*row; 9];
        cases[0].station_uuid = [0; 16];
        cases[1].account_uuid = [0; 16];
        cases[2].credential_version = [0; 16];
        cases[3].local_label = 0;
        cases[4].local_label = 43;
        cases[5].directory_password.length = 0;
        cases[6].role = 0;
        cases[7].proxy_credential_version = [4; 16];
        cases[8].proxy_password = row.directory_password;
        for (index, candidate) in cases.iter().enumerate() {
            // The original configuration and every borrowed span remain live here.
            assert!(unsafe { capture(candidate) }.is_none(), "case {index}");
        }
        let (_, original) = unsafe { capture(row) }.unwrap();
        assert!(original.key == key());
    });
}

#[test]
fn proxy_capture_keeps_independent_scope_and_direct_ignores_inactive_port() {
    use super::account::capture;

    config_with(
        5198,
        |c| c.transport.proxy_port = 8100,
        |row| {
            let (_, direct) = unsafe { capture(row) }.unwrap();
            assert!(direct.settings.proxy.is_none());
            assert!(direct.credentials().proxy.is_none());
            assert!(direct.key.proxy_credential_version.is_none());
        },
    );

    let host = b"fixture.invalid";
    let secret = b"fixture-proxy-password";
    config_with(
        5198,
        |c| {
            c.transport.kind = 1;
            c.transport.proxy_port = 8100;
            c.transport.proxy_host = echo::ByteSpan {
                data: host.as_ptr(),
                length: host.len(),
            };
        },
        |row| {
            assert!(unsafe { capture(row) }.is_none());
            let mut row = *row;
            row.proxy_credential_version = [4; 16];
            assert!(unsafe { capture(&row) }.is_none());
            row.proxy_password = abi::rptadv_peer_bytes_v1 {
                data: secret.as_ptr(),
                length: secret.len(),
            };
            let mut missing = row;
            missing.proxy_password.data = ptr::null();
            assert!(unsafe { capture(&missing) }.is_none());
            let (_, proxy) = unsafe { capture(&row) }.unwrap();
            assert_eq!(
                proxy.settings.proxy.as_ref().unwrap().host,
                "fixture.invalid"
            );
            assert_eq!(
                proxy.key.proxy_credential_version,
                Some(Uuid::from_bytes([4; 16]))
            );
            assert_ne!(proxy.key.proxy_credential_version, Some(proxy.key.version));
            assert_eq!(
                proxy.credentials().directory,
                Some(b"fixture-writeonly".as_slice())
            );
            assert_eq!(proxy.credentials().proxy, Some(secret.as_slice()));
        },
    );
}

#[test]
fn worker_uses_fixed_authenticated_systemd_socket() {
    let gateway = Gateway::systemd().unwrap();
    assert_eq!(gateway.path, PathBuf::from(SOCKET));
    assert_eq!((gateway.uid, gateway.pid), (0, 1));
}

#[test]
fn reject_proxy_malformed_rows_and_unsupported_output_before_any_socket() {
    let owner = selected(std::env::temp_dir().join(Uuid::new_v4().to_string()));
    let host = owner.descriptor();
    let ctx = host.context;
    // SAFETY: the controller owner and all prefixes outlive their synchronous
    // checks. Invalid list pointers are rejected before any element is read.
    unsafe {
        let f = &*host.managed_echo_provider;
        let begin = f.begin.unwrap();
        let submit = f.row.unwrap();
        let step = f.step.unwrap();
        assert_eq!(begin(ptr::null_mut(), 0, 1), -1);
        assert_eq!(step(ctx, 1, 1), -1);
        assert_eq!(begin(ctx, 0, 0), -1);
        assert_eq!(begin(ctx, 0, 1), 0);
        assert_eq!(step(ctx, 1, 5), -1);
        let observe = f.observe.unwrap();
        let k = key();
        let query = |p, a, out| observe(ctx, p, a, k.label, out);
        let p = k.port.as_bytes().as_ptr();
        let a = k.account.as_bytes().as_ptr();
        let mut status: abi::rptadv_managed_echo_status_v1 = std::mem::zeroed();
        assert_eq!(query(ptr::null(), a, &mut status), -1);
        assert_eq!(query(p, ptr::null(), &mut status), -1);
        assert_eq!(query(p, a, ptr::null_mut()), -1);
        assert_eq!(query(p, a, ptr::dangling_mut::<u8>().cast()), -1);
        assert_eq!(query(p, a, &mut status), -1);
        status.struct_size = size_of_val(&status) as u32;
        assert_eq!(query(p, a, &mut status), -1);
        for which in 0..5 {
            config_with(
                5198,
                |s| match which {
                    0 => s.enabled = 0,
                    1 => s.transport.kind = 1,
                    2 => s.transport.directory_servers.count = usize::MAX,
                    3 => s.transport.directory_servers.items = ptr::null(),
                    _ => s.transport.directory_servers.items = ptr::dangling::<u8>().cast(),
                },
                |row| assert_eq!(submit(ctx, 1, row), -1),
            );
        }
        config(5198, |row| {
            for _ in 0..512 {
                assert_eq!(submit(ctx, 1, row), 0);
            }
            assert_eq!(submit(ctx, 1, row), -1);
        });
    }
    // Drop also has to drain the owner if Product never reached finish.
}

#[test]
fn stopped_adoption_rejects_future_work() {
    let owner = selected(std::env::temp_dir().join(Uuid::new_v4().to_string()));
    let host = owner.descriptor();
    let ctx = host.context;
    unsafe {
        let f = &*host.managed_echo_provider;
        assert_eq!(f.begin.unwrap()(ctx, 0, 1), 0);
        config(5198, |r| assert_eq!(f.row.unwrap()(ctx, 1, r), 0));
        let step = f.step.unwrap();
        assert_eq!(poll(|| step(ctx, 1, 1)), -1);
        assert_eq!(step(ctx, 1, 1), -1);
        config(5198, |r| assert_eq!(f.row.unwrap()(ctx, 1, r), -1));
        shutdown(host);
        assert_eq!(f.begin.unwrap()(ctx, 0, 2), -1);
    }
}

#[test]
fn installed_mode_selects_just_one_managed_echo_table_without_opening_an_account() {
    const CHILD: &str = "RPTADV_TEST_GATEWAY_ENTRY";
    const FLAG: &str = "RPT_ADVANCED_ECHOLINK_GATEWAY";
    let Ok(mode) = std::env::var(CHILD) else {
        for choice in ["native", "direct", "invalid"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .arg("installed_mode_selects_just_one_managed_echo_table")
                .env(CHILD, choice);
            if choice == "native" {
                child.env_remove(FLAG);
            } else {
                child.env(FLAG, choice);
            }
            let out = child.output().unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{choice} {}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
        return;
    };
    let mut owner = HostServicesOwner::new(None).unwrap();
    // No account is submitted. The unused descriptors contain only null
    // callbacks and scalar fields and have the lifetime of this test child.
    let descriptors = unsafe {
        let mut product: abi::rptadv_product_descriptor_v1 = std::mem::zeroed();
        product.incoming = Some(deny);
        crate::providers::ProductRuntimeDescriptors {
            product: Box::leak(Box::new(product)),
            control: Box::leak(Box::new(std::mem::zeroed())),
            file: Box::leak(Box::new(std::mem::zeroed())),
            speech: Box::leak(Box::new(std::mem::zeroed())),
        }
    };
    assert!(owner.install_managed_echo(&descriptors).is_ok(), "{mode}");
    assert!(owner.context.echo_gateway.is_some());
    {
        let h = owner.descriptor();
        unsafe extern "C" fn current(_: *mut c_void) -> u32 {
            1
        }
        let mut out = ptr::null_mut();
        let local = key().port.to_string();
        let destination = b"EchoLink/123456";
        assert_eq!(
            unsafe {
                h.peer_dial.unwrap()(
                    h.context,
                    destination.as_ptr().cast(),
                    destination.len(),
                    local.as_ptr().cast(),
                    local.len(),
                    960,
                    Some(current),
                    ptr::null_mut(),
                    &mut out,
                )
            },
            -1
        );
        assert!(out.is_null());
        shutdown(h);
    }
}

#[test]
fn account_capture_requires_both_versioned_headers_and_bounded_spans() {
    use super::account::capture;

    // Missing storage must be refused before reading either header.
    assert!(unsafe { capture(ptr::null()) }.is_none());
    config(5198, |row| {
        let long = [b'x'; 4097];
        let mut rows = [*row; 5];
        rows[0].struct_size -= 1;
        rows[1].abi_version = 2;
        rows[2].settings = ptr::null();
        rows[3].directory_password.data = ptr::null();
        rows[4].directory_password = abi::rptadv_peer_bytes_v1 {
            data: long.as_ptr(),
            length: long.len(),
        };
        for candidate in rows {
            // All non-null spans borrow live storage for this synchronous copy.
            assert!(unsafe { capture(&candidate) }.is_none());
        }
    });
    for case in 0..5 {
        config_with(
            5198,
            |settings| match case {
                0 => settings.struct_size -= 1,
                1 => settings.abi_version = 2,
                2 => settings.local_node.data = ptr::null(),
                3 => {
                    let long = b"123456789012345678901234567890123";
                    settings.local_node = echo::ByteSpan {
                        data: long.as_ptr(),
                        length: long.len(),
                    };
                }
                _ => {
                    settings.transport.kind = 1;
                    settings.transport.proxy_port = 8100;
                    settings.transport.proxy_host = echo::ByteSpan::default();
                }
            },
            |row| assert!(unsafe { capture(row) }.is_none(), "case {case}"),
        );
    }
}

#[test]
fn account_capture_refuses_misaligned_live_header_storage() {
    use super::account::capture;
    config(5198, |row| {
        assert!(unsafe { capture(row) }.is_some());
        // Both addresses remain within their live fixture records; neither is
        // a suitably aligned header, so capture must reject before reading it.
        let unaligned = ptr::from_ref(row).cast::<u8>().wrapping_add(1).cast();
        assert!(unsafe { capture(unaligned) }.is_none());
        let mut nested = *row;
        nested.settings = row.settings.cast::<u8>().wrapping_add(1).cast();
        assert!(unsafe { capture(&nested) }.is_none());
    });
}

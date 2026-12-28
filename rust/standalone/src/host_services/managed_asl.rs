//! Managed ordinary IAX transactions. Only the frontend thread owns a listener.
use super::*;
use crate::iax::{managed::Authority, playout::Delays};
use rptadv_peer_support::allstarlink::registration::{
    ManagedRegistrar, RegistrarIdentity, RegistrarState,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::{NonZeroU16, NonZeroU64},
    sync::{Condvar, Mutex},
    thread::JoinHandle,
    time::Duration,
};

#[cfg(test)]
#[path = "managed_asl/fixture.rs"]
mod grouped_fixture;
mod grouped_transport;
pub(super) mod peers;
use peers::{Admission, PeerRegistry};
fn frontend<'a>(raw: *mut c_void) -> Option<&'a Frontend> {
    if raw.is_null() {
        return None;
    }
    // The frontend field is installed before product start and remains immutable through stop.
    unsafe { (&*ptr::addr_of!((*raw.cast::<StandaloneHostContext>()).asl)).as_ref() }
}

pub(super) static OPERATIONS: abi::rptadv_asl_provider_v2 = abi::rptadv_asl_provider_v2 {
    struct_size: size_of::<abi::rptadv_asl_provider_v2>() as u32,
    abi_version: 2,
    media_kind: 1,
    reserved: 0,
    prepare: Some(prepare),
    step: Some(step),
    observe: Some(observe),
    originate: Some(peers::originate_gateway),
    prepare_with_codecs: Some(prepare_with_codecs),
    peer_codec: Some(peer_codec),
    peer_radio_ingress: Some(peer_radio_ingress),
};

unsafe extern "C" fn peer_radio_ingress(
    handle: *const c_void,
    output: *mut abi::rptadv_asl_radio_ingress_v1,
) -> i32 {
    boundary(-1, || {
        let Some(HostPeer::Gateway(peer)) = (unsafe { handle.cast::<HostPeer>().as_ref() }) else {
            return 0;
        };
        if output.is_null()
            || !output.is_aligned()
            || unsafe { output.cast::<u32>().read() }
                < size_of::<abi::rptadv_asl_radio_ingress_v1>() as u32
            || unsafe { output.cast::<u32>().add(1).read() } != 1
        {
            return -1;
        }
        peer.radio_owner_snapshot(unsafe { &mut *output })
    })
}

/// Read the selected codec from the unique peer during product attachment.
unsafe extern "C" fn peer_codec(
    handle: *const c_void,
    selector: *mut u8,
    capacity: usize,
) -> usize {
    boundary(0, || {
        let Some(codec) = (unsafe { peer_codec_name(handle) }) else {
            return 0;
        };
        if selector.is_null() || codec.len() > capacity {
            return 0;
        }
        unsafe { ptr::copy_nonoverlapping(codec.as_ptr(), selector, codec.len()) };
        codec.len()
    })
}

/// Copy the product's codec orders as part of the same dormant listener selection.
unsafe extern "C" fn prepare_with_codecs(
    host: *mut c_void,
    basis: u64,
    attempt: u64,
    rows: *const abi::rptadv_asl_account_v2,
    count: usize,
    product: *const abi::rptadv_asl_admission_v1,
    policies: *const abi::rptadv_asl_codec_policy_v1,
    policy_count: usize,
    out: *mut *mut c_void,
) -> i32 {
    prepare_rows(
        host,
        (basis, attempt),
        (rows, count),
        product,
        || unsafe { copy_codec_orders(policies, policy_count) },
        out,
    )
}

fn valid_policy_extent(policies: *const abi::rptadv_asl_codec_policy_v1, count: usize) -> bool {
    !policies.is_null()
        && policies.is_aligned()
        && count <= isize::MAX as usize / size_of::<abi::rptadv_asl_codec_policy_v1>()
}

unsafe fn copy_codec_orders(
    policies: *const abi::rptadv_asl_codec_policy_v1,
    count: usize,
) -> Option<CodecOrders> {
    let mut orders = CodecOrders::new();
    if count == 0 {
        return Some(orders);
    }
    if !valid_policy_extent(policies, count) {
        return None;
    }
    for policy in unsafe { std::slice::from_raw_parts(policies, count) } {
        let local = NonZeroU64::new(policy.local_node)?;
        let remote = unsafe { borrowed(policy.remote, 63) }?;
        if !remote.bytes().all(|digit| digit.is_ascii_digit()) {
            return None;
        }
        let codecs = unsafe { borrowed(policy.codecs, isize::MAX as usize) }?
            .split(',')
            .map(str::to_owned)
            .collect::<Arc<[_]>>();
        if codecs.iter().any(String::is_empty)
            || orders
                .entry(local)
                .or_default()
                .insert(remote.into(), codecs)
                .is_some()
        {
            return None;
        }
    }
    Some(orders)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, sync::mpsc};

    #[test]
    fn managed_asl_resolves_without_an_ordinary_iax_client() {
        unsafe extern "C" fn collect(context: *mut c_void, text: *const c_char, length: usize) {
            // SAFETY: the host calls synchronously with the live sink and address bytes.
            let results = unsafe { &mut *context.cast::<Vec<String>>() };
            if let Some(address) = unsafe { input(text, length) } {
                results.push(address.to_owned());
            }
        }

        let fixture = grouped_fixture::Fixture::start();
        let mut owner = HostServicesOwner::new(None).unwrap();
        fixture.install(&mut owner);
        owner.open_asl();
        let host = owner.descriptor();
        let slot = owner.context.asl_directory.as_ref().unwrap();
        // A non-directory cannot contain the resolver. The next real lookup must retry.
        let missing = std::path::Path::new("/dev/null");
        assert!(AslDirectory::resolve(slot, Some(missing)).is_none());
        assert!(slot.get().is_none());
        for _ in 0..2 {
            let mut results = Vec::<String>::new();
            // SAFETY: owner retains the table and the sink borrows this vector only here.
            let status = unsafe {
                host.directory_addresses.unwrap()(
                    host.context,
                    c"127.0.0.1".as_ptr(),
                    9,
                    4569,
                    Some(collect),
                    ptr::from_mut(&mut results).cast(),
                )
            };
            assert_eq!(status, 0);
            assert_eq!(results, ["127.0.0.1"]);
            assert!(slot.get().is_some());
            assert!(owner.context.selected_ingress().is_none());
        }
        assert!(owner.join_asl());
    }

    thread_local! {
        static OBSERVING: RefCell<Option<mpsc::Sender<()>>> = const { RefCell::new(None) };
    }

    pub(super) fn before_observing_worker() {
        OBSERVING.with(|slot| {
            if let Some(send) = slot.take() {
                let _ = send.send(());
            }
        });
    }

    #[test]
    fn grouped_frontend_reports_transport_startup_failure() {
        let mut config = grouped_fixture::config();
        config.refuse_start = true;
        let Err(error) = Frontend::start(config) else {
            panic!("grouped frontend published a failed transport");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::Other);
    }

    #[test]
    fn empty_provider_inputs_and_codec_policy_extents_are_checked_before_copying() {
        assert!(frontend(ptr::null_mut()).is_none());
        let mut selector = [b'X'; 4];
        // SAFETY: A missing peer has no codec. The supplied output is writable.
        assert_eq!(
            unsafe { peer_codec(ptr::null(), selector.as_mut_ptr(), selector.len()) },
            0
        );
        assert_eq!(&selector, b"XXXX");
        // SAFETY: Both null inputs are rejected or treated as an empty table before any read.
        assert!(
            unsafe { copy_codec_orders(ptr::null(), 0) }
                .unwrap()
                .is_empty()
        );
        assert!(unsafe { copy_codec_orders(ptr::null(), 1) }.is_none());
        let policy = abi::rptadv_asl_codec_policy_v1 {
            local_node: 716701,
            remote: abi::rptadv_peer_bytes_v1 {
                data: ptr::null(),
                length: 0,
            },
            codecs: abi::rptadv_peer_bytes_v1 {
                data: b"ulaw".as_ptr(),
                length: 4,
            },
        };
        let start = ptr::from_ref(&policy);
        let limit = isize::MAX as usize / std::mem::size_of_val(&policy);
        assert!(valid_policy_extent(start, limit));
        assert!(!valid_policy_extent(start, limit + 1));
        assert!(!valid_policy_extent(
            start.cast::<u8>().wrapping_add(1).cast(),
            1
        ));
        // SAFETY: The sole row and its string have their advertised extents.
        assert_eq!(unsafe { copy_codec_orders(start, 1) }.unwrap().len(), 1);
    }

    #[test]
    #[ignore = "requires isolated signed installed registrar companion fixture"]
    fn installed_frontend_starts_and_retires_exact_registrar() {
        use std::{
            os::unix::fs::{FileTypeExt, MetadataExt},
            time::Instant,
        };
        assert_eq!(
            std::fs::read_to_string("/proc/1/comm").unwrap().trim(),
            "systemd"
        );
        assert_eq!(
            std::fs::read_dir("/sys/class/net")
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect::<Vec<_>>(),
            [std::ffi::OsString::from("lo")]
        );
        let socket = std::fs::symlink_metadata("/run/rpt-advanced-asl-register.sock").unwrap();
        assert!(socket.file_type().is_socket());
        assert_ne!(rptadv_station_ipc::service_uid(), 0);
        assert_eq!(socket.uid(), rptadv_station_ipc::service_uid());

        unsafe extern "C" fn deny(
            _: *const abi::rptadv_asl_identity_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: *mut *mut c_void,
        ) -> i32 {
            -1
        }
        unsafe extern "C" fn complete(_: *mut c_void, _: *mut c_void) -> i32 {
            -1
        }
        let fixture = grouped_fixture::Fixture::start();
        let mut host = HostServicesOwner::new(None).unwrap();
        fixture.install(&mut host);
        let local = Authority {
            station: [1; 16],
            account: [2; 16],
            port: NonZeroU16::new(4569).unwrap(),
            wire: NonZeroU64::new(716703).unwrap(),
            generation: NonZeroU64::MIN,
        };
        let span = |bytes: &[u8]| abi::rptadv_peer_bytes_v1 {
            data: bytes.as_ptr(),
            length: bytes.len(),
        };
        let row = abi::rptadv_asl_account_v2 {
            struct_size: size_of::<abi::rptadv_asl_account_v2>() as u32,
            abi_version: 2,
            id: identity(local),
            jitter_min_ms: 20,
            jitter_initial_ms: 40,
            jitter_max_ms: 100,
            registration_interval_s: 60,
            registration_url: span(b"https://127.0.0.1:1/"),
            record_version: [3; 16],
            registration_credential: span(b"offline-fixture-only"),
            admission_changed: 0,
            jitter_authored: 0,
        };
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(deny),
            complete: Some(complete),
        };
        let context = host.descriptor().context;
        let prepare = |basis, attempt, rows: &[abi::rptadv_asl_account_v2]| {
            let mut token = ptr::null_mut();
            assert_eq!(
                unsafe {
                    OPERATIONS.prepare.unwrap()(
                        context,
                        basis,
                        attempt,
                        rows.as_ptr(),
                        rows.len(),
                        &admission,
                        &mut token,
                    )
                },
                0
            );
            assert!(!token.is_null());
            token
        };
        let phases = |token, phases: &[u32]| {
            for &phase in phases {
                let deadline = Instant::now() + Duration::from_secs(8);
                loop {
                    let r = unsafe { OPERATIONS.step.unwrap()(context, token, phase) };
                    if r == 0 {
                        break;
                    }
                    assert_eq!(r, 1);
                    assert!(
                        Instant::now() < deadline,
                        "installed registrar phase timed out"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        };
        phases(prepare(0, 1, &[row]), &[1, 2, 4]);
        let mut state = 0;
        assert_eq!(
            unsafe { OPERATIONS.observe.unwrap()(context, &identity(local), &mut state) },
            0
        );
        assert!(
            matches!(state, 2 | 4),
            "selected registrar must be active or retrying: {state}"
        );
        phases(prepare(1, 2, &[]), &[1, 2, 4]);
        assert_eq!(
            unsafe { OPERATIONS.observe.unwrap()(context, &identity(local), &mut state) },
            -1
        );
        assert!(host.join_asl());
    }

    #[test]
    fn reversing_a_registrar_change_restarts_the_published_registrar() {
        use std::time::Instant;

        unsafe extern "C" fn authorize(
            _: *const abi::rptadv_asl_identity_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: *mut *mut c_void,
        ) -> i32 {
            -1
        }
        unsafe extern "C" fn complete(_: *mut c_void, peer: *mut c_void) -> i32 {
            i32::from(!peer.is_null())
        }
        fn wait_for(description: &str, mut ready: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(Instant::now() < deadline, "{description}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        // All row, string and callback storage below lives through the synchronous copy.
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(authorize),
            complete: Some(complete),
        };
        let fixture =
            rptadv_peer_support::allstarlink::registration::fixture::Fixture::new().unwrap();
        let incumbent = "https://incumbent.invalid/";
        let candidate = "https://candidate.invalid/";
        let local = Authority {
            station: [1; 16],
            account: [2; 16],
            port: NonZeroU16::new(4569).unwrap(),
            wire: NonZeroU64::new(716703).unwrap(),
            generation: NonZeroU64::MIN,
        };
        let mut host = HostServicesOwner::new(None).unwrap();
        let grouped_fixture = grouped_fixture::Fixture::start();
        grouped_fixture.install(&mut host);
        assert!(host.install_grouped_asl(grouped_fixture::config()).is_err());
        host.context
            .asl
            .as_ref()
            .unwrap()
            .shared
            .lock()
            .registrar_fixture = Some(fixture.path().into());
        let context = host.descriptor().context;
        let prepare_selection =
            |basis,
             attempt,
             rows: &[abi::rptadv_asl_account_v2],
             policies: &[abi::rptadv_asl_codec_policy_v1]| {
                let mut token = ptr::dangling_mut();
                let result = unsafe {
                    OPERATIONS.prepare_with_codecs.unwrap()(
                        context,
                        basis,
                        attempt,
                        rows.as_ptr(),
                        rows.len(),
                        &admission,
                        policies.as_ptr(),
                        policies.len(),
                        &mut token,
                    )
                };
                (result, token)
            };
        let prepare = |basis, attempt, rows: &[abi::rptadv_asl_account_v2]| {
            let (result, token) = prepare_selection(basis, attempt, rows, &[]);
            assert_eq!(result, 0);
            assert!(!token.is_null());
            token
        };
        let span = |bytes: &[u8]| abi::rptadv_peer_bytes_v1 {
            data: bytes.as_ptr(),
            length: bytes.len(),
        };
        let registration_row = |url: &str, record_version, initial| abi::rptadv_asl_account_v2 {
            struct_size: size_of::<abi::rptadv_asl_account_v2>() as u32,
            abi_version: 2,
            id: identity(local),
            jitter_min_ms: 20,
            jitter_initial_ms: initial,
            jitter_max_ms: 100,
            registration_interval_s: 600,
            registration_url: span(url.as_bytes()),
            record_version,
            registration_credential: span(b"fixture-only"),
            admission_changed: 0,
            jitter_authored: 0,
        };
        let prepare_registrar = |basis, attempt, url: &str, record_version, initial| {
            let row = registration_row(url, record_version, initial);
            prepare(basis, attempt, &[row])
        };
        let complete_phase = |token, phase, expected| {
            wait_for("managed ASL phase timed out", || {
                let result = unsafe { OPERATIONS.step.unwrap()(context, token, phase) };
                assert!(
                    result == 1 || result == expected,
                    "phase {phase} returned {result}, expected {expected}"
                );
                result == expected
            });
        };
        let step = |token, phases: &[u32]| {
            for &phase in phases {
                complete_phase(token, phase, 0);
            }
        };
        let observe = || {
            let mut state = 0;
            let result =
                unsafe { OPERATIONS.observe.unwrap()(context, &identity(local), &mut state) };
            (result, state)
        };
        let connect = |endpoint: &str| {
            let exchange = fixture.next().unwrap();
            assert_eq!(exchange.endpoint, endpoint);
            exchange
        };
        let witness = |endpoint: &str| {
            drop(connect(endpoint));
            wait_for("published registrar did not report Retry", || {
                observe() == (0, 4)
            });
        };
        let shared = &host.context.asl.as_ref().unwrap().shared;
        let wait_pending = |token, phase| {
            assert_eq!(
                unsafe { OPERATIONS.step.unwrap()(context, token, phase) },
                1
            );
            wait_for(
                "registrar withdrawal did not defer the native phase",
                || shared.lock().pending.as_ref().and_then(|p| p.reply) == Some((phase, 1)),
            );
            assert_eq!(observe(), (0, 5));
        };

        // A native grouped refusal applies nothing and leaves its control grant usable.
        grouped_fixture.refuse_apply(1);
        // Rejected boundary requests never start a selection or keep a stale token.
        let empty = ptr::null();
        let mut status = 91;
        let mut token = ptr::dangling_mut();
        // SAFETY: Missing arguments are rejected before dereferencing their contents.
        unsafe {
            assert_eq!(
                OPERATIONS.observe.unwrap()(context, ptr::null(), &mut status),
                -1
            );
            assert_eq!(status, 0);
            assert_eq!(OPERATIONS.step.unwrap()(ptr::null_mut(), token, 1), -1);
            let begin = OPERATIONS.prepare.unwrap();
            for invalid in [
                abi::rptadv_asl_admission_v1 {
                    abi_version: 2,
                    ..admission
                },
                abi::rptadv_asl_admission_v1 {
                    struct_size: 0,
                    ..admission
                },
                abi::rptadv_asl_admission_v1 {
                    authorize: None,
                    ..admission
                },
                abi::rptadv_asl_admission_v1 {
                    complete: None,
                    ..admission
                },
            ] {
                assert_eq!(begin(context, 0, 1, empty, 0, &invalid, &mut token), -1);
                assert!(token.is_null());
            }
            assert_eq!(
                begin(context, 0, 1, empty, 0, &admission, ptr::null_mut()),
                -1
            );
            for (rows, callbacks) in [
                (1, ptr::from_ref(&admission)),
                (32_769, ptr::from_ref(&admission)),
                (0, ptr::null()),
            ] {
                assert_eq!(begin(context, 0, 1, empty, rows, callbacks, &mut token), -1);
                assert!(token.is_null());
            }
        }
        assert!(shared.lock().pending.is_none());
        let unavailable = prepare_registrar(0, 1, incumbent, [3; 16], 40);
        assert_eq!(
            unsafe { OPERATIONS.step.unwrap()(context, unavailable, 5) },
            -1
        );
        assert_eq!(prepare_selection(0, 2, &[], &[]), (-1, ptr::null_mut()));
        complete_phase(unavailable, 2, -1);
        complete_phase(unavailable, 1, -1);
        complete_phase(unavailable, 4, -1);
        assert_eq!(observe(), (-1, 0));
        assert!(matches!(fixture.try_next(), Err(mpsc::TryRecvError::Empty)));
        step(unavailable, &[3, 4]);
        complete_phase(unavailable, 4, -1);

        let first = prepare_registrar(0, 2, incumbent, [3; 16], 40);
        step(first, &[1]);
        let incumbent_stream = connect(incumbent);
        // Retry apply while the same worker request still owns the registrar.
        step(first, &[1, 2, 4]);
        assert_eq!(observe(), (0, 2));
        assert!(matches!(fixture.try_next(), Err(mpsc::TryRecvError::Empty)));

        // Reject inconsistent snapshots without consuming the attempt or changing the live registrar.
        let plain_url = "http://incumbent.invalid/";
        let row = registration_row(incumbent, [3; 16], 60);
        let policy = |remote: &[u8], codecs: &[u8]| abi::rptadv_asl_codec_policy_v1 {
            local_node: local.wire.get(),
            remote: span(remote),
            codecs: span(codecs),
        };
        for (basis, attempt) in [(1, 3), (2, 2)] {
            assert_eq!(
                prepare_selection(basis, attempt, &[], &[]),
                (-1, ptr::null_mut())
            );
        }
        for header in [
            abi::rptadv_asl_account_v2 {
                struct_size: 0,
                ..row
            },
            abi::rptadv_asl_account_v2 {
                abi_version: 1,
                ..row
            },
            abi::rptadv_asl_account_v2 {
                admission_changed: 2,
                ..row
            },
            abi::rptadv_asl_account_v2 {
                jitter_authored: 2,
                ..row
            },
            abi::rptadv_asl_account_v2 {
                jitter_max_ms: 10,
                ..row
            },
        ] {
            assert_eq!(
                prepare_selection(2, 3, &[header], &[]),
                (-1, ptr::null_mut())
            );
        }
        let rows = [
            row.id,
            abi::rptadv_asl_identity_v1 {
                station_uuid: [8; 16],
                ..row.id
            },
            abi::rptadv_asl_identity_v1 {
                station_uuid: [8; 16],
                wire: 716702,
                ..row.id
            },
        ];
        for id in rows {
            let duplicate = abi::rptadv_asl_account_v2 { id, ..row };
            assert_eq!(
                prepare_selection(2, 3, &[row, duplicate], &[]),
                (-1, ptr::null_mut())
            );
        }
        let unused = [policy(b"716704", b"ulaw")];
        assert_eq!(prepare_selection(2, 3, &[], &unused), (-1, ptr::null_mut()));
        assert_eq!(observe(), (0, 2));
        let foreign = [policy(b"EchoLink/716704", b"ulaw")];
        let empty_codec = [policy(b"716704", b"ulaw,")];
        let duplicate = [policy(b"716704", b"ulaw"), policy(b"716704", b"alaw")];
        for (label, policies) in [
            ("foreign peer selector", foreign.as_slice()),
            ("empty codec", empty_codec.as_slice()),
            ("duplicate peer policy", duplicate.as_slice()),
        ] {
            assert_eq!(
                prepare_selection(2, 3, std::slice::from_ref(&row), policies),
                (-1, ptr::null_mut()),
                "{label}",
            );
            assert_eq!(observe(), (0, 2), "{label}");
        }
        for (label, candidate) in [
            (
                "missing credential",
                abi::rptadv_asl_account_v2 {
                    registration_credential: span(b""),
                    ..row
                },
            ),
            (
                "non-HTTPS registrar",
                abi::rptadv_asl_account_v2 {
                    registration_url: span(plain_url.as_bytes()),
                    ..row
                },
            ),
            (
                "missing credential version",
                abi::rptadv_asl_account_v2 {
                    record_version: [0; 16],
                    ..row
                },
            ),
        ] {
            assert_eq!(
                prepare_selection(2, 3, &[candidate], &[]),
                (-1, ptr::null_mut()),
                "{label}",
            );
            assert_eq!(observe(), (0, 2), "{label}");
        }

        // A delay-only change leaves the unchanged registration in flight.
        let retained = prepare_registrar(2, 3, incumbent, [3; 16], 60);
        step(retained, &[1, 2, 4]);
        assert_eq!(observe(), (0, 2));
        assert_eq!(
            shared.lock().published[&local.station].delays,
            Delays::new(20, 60, 100).unwrap()
        );

        // Cancel the staged replacement while the incumbent request is still in flight.
        let cancelled = prepare_registrar(3, 4, candidate, [4; 16], 60);
        step(cancelled, &[3, 4]);
        assert_eq!(observe(), (0, 2));
        assert!(matches!(fixture.try_next(), Err(mpsc::TryRecvError::Empty)));

        let interrupted = prepare_registrar(3, 5, candidate, [4; 16], 60);
        // The registrar worker is still active when apply withdraws the published owner.
        wait_pending(interrupted, 1);
        wait_pending(interrupted, 3);
        drop(incumbent_stream);
        step(interrupted, &[3, 4]);
        witness(incumbent);

        let replacement = prepare_registrar(3, 6, candidate, [4; 16], 60);
        step(replacement, &[1, 2]);
        witness(candidate);
        // The listener has reversed before the replacement registrar can start.
        // A transient launch failure must keep all other phases fenced.
        shared.lock().next_registrar_start = Some(|_| Err(std::io::ErrorKind::WouldBlock.into()));
        complete_phase(replacement, 3, -1);
        assert_eq!(observe(), (0, 5));
        assert!(matches!(fixture.try_next(), Err(mpsc::TryRecvError::Empty)));
        for phase in [1, 2, 4] {
            complete_phase(replacement, phase, -1);
        }
        step(replacement, &[3]);
        // A late apply or publish cannot revive the reversed selection.
        complete_phase(replacement, 1, -1);
        complete_phase(replacement, 2, -1);
        step(replacement, &[4]);
        witness(incumbent);
        let prior_worker = {
            let state = shared.lock();
            Arc::clone(state.published[&local.station].worker.as_ref().unwrap())
        };

        let disabled = abi::rptadv_asl_account_v2 {
            registration_credential: span(b""),
            record_version: [0; 16],
            ..row
        };
        step(prepare(3, 7, &[disabled]), &[1, 2, 4]);
        assert_eq!(observe(), (0, 0));
        {
            let state = shared.lock();
            let selected = &state.published[&local.station];
            assert_eq!(selected.authority, local);
            assert!(selected.worker.is_none());
        }
        assert!(grouped_fixture.observed_transition("finish", 7));
        assert_eq!(
            prior_worker.lock().unwrap().state(),
            RegistrarState::Withdrawn
        );
        assert!(matches!(fixture.try_next(), Err(mpsc::TryRecvError::Empty)));

        let restarted = prepare_registrar(7, 8, incumbent, [3; 16], 60);
        step(restarted, &[1, 2, 4]);
        witness(incumbent);
        {
            let state = shared.lock();
            let selected = &state.published[&local.station];
            assert_eq!(selected.authority, local);
            assert!(!Arc::ptr_eq(
                &prior_worker,
                selected.worker.as_ref().unwrap()
            ));
        }
        assert!(grouped_fixture.observed_transition("finish", 8));
        step(prepare(8, 9, &[]), &[1, 2, 4]);
        assert_eq!(observe(), (-1, 0));
        assert!(host.join_asl());

        let mut retired = ptr::dangling_mut();
        assert_eq!(
            unsafe {
                OPERATIONS.prepare_with_codecs.unwrap()(
                    context,
                    9,
                    10,
                    ptr::null(),
                    0,
                    &admission,
                    ptr::null(),
                    0,
                    &mut retired,
                )
            },
            -1
        );
        assert!(retired.is_null());
    }

    #[test]
    fn registrar_observation_leaves_publication_available_to_reversal() {
        let mut host = HostServicesOwner::new(None).unwrap();
        let shared = Arc::new(Shared {
            state: Default::default(),
            wake: Condvar::new(),
            network: grouped_fixture::config(),
        });
        host.context.asl = Some(Frontend {
            shared: Arc::clone(&shared),
            thread: None,
        });
        let local = Authority {
            station: [1; 16],
            account: [2; 16],
            port: NonZeroU16::new(4569).unwrap(),
            wire: NonZeroU64::new(716701).unwrap(),
            generation: NonZeroU64::MIN,
        };
        let registration = Registration {
            version: [3; 16],
            url: "https://127.0.0.1/".into(),
            seconds: 60,
        };
        let id = RegistrarIdentity {
            station: local.station,
            account: local.account,
            record_version: registration.version,
            attempt: NonZeroU64::MIN,
        };
        let mut old = ManagedRegistrar::prepare(
            id,
            local.wire,
            Some(&registration.url),
            local.port,
            registration.seconds,
            Some("fixture"),
        )
        .unwrap();
        assert!(old.withdraw());
        let old = Arc::new(Mutex::new(old));
        {
            let mut state = shared.lock();
            state.registrar_serial = id.attempt.get();
            state.published.insert(
                local.station,
                Row {
                    authority: local,
                    delays: Delays::new(20, 40, 100).unwrap(),
                    codecs: PeerCodecOrders::new(),
                    worker: Some(old.clone()),
                    registration: Some(registration),
                },
            );
        }

        let (ready, locked) = mpsc::channel();
        let (enter, observe_started) = mpsc::channel();
        let replacement = std::thread::spawn(move || {
            let old = old.lock().unwrap();
            ready.send(()).unwrap();
            observe_started
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            // The reverse owner already holds the preceding worker. Fail promptly if
            // publication is unavailable, releasing the worker so the observer can exit.
            let Ok(mut state) = shared.state.try_lock() else {
                return false;
            };
            let next = serial(&mut state.registrar_serial).unwrap();
            state.published.get_mut(&local.station).unwrap().worker =
                Some(Arc::new(Mutex::new(old.replacement(next))));
            true
        });
        locked.recv_timeout(Duration::from_secs(5)).unwrap();
        OBSERVING.with(|slot| {
            *slot.borrow_mut() = Some(enter);
        });
        let mut status = 0;
        let result = unsafe { observe(host.descriptor().context, &identity(local), &mut status) };
        assert!(
            replacement.join().unwrap(),
            "observer retained publication while waiting for the selected worker"
        );
        assert!(
            matches!((result, status), (0, 1) | (-1, 0)),
            "observer exposed the withdrawn registrar"
        );
        // Once reversal has installed the prepared replacement, a fresh observation sees its state.
        let result = unsafe { observe(host.descriptor().context, &identity(local), &mut status) };
        assert_eq!((result, status), (0, 1));
    }
}

const POLL_DELAY: Duration = Duration::from_millis(5);
fn idle_admissions(_: &PeerRegistry) -> bool {
    true
}
#[cfg(test)]
use tests::before_observing_worker;
type NetworkAccess = GroupConfig;
#[derive(Clone)]
pub(super) struct GroupConfig {
    pub(super) station: uuid::Uuid,
    pub(super) sdk: gateway_pcm::Sdk,
    #[cfg(test)]
    endpoint: Option<(std::path::PathBuf, u32, i32)>,
    #[cfg(test)]
    refuse_start: bool,
}
impl GroupConfig {
    pub(super) fn new(station: uuid::Uuid, sdk: gateway_pcm::Sdk) -> Self {
        Self {
            station,
            sdk,
            #[cfg(test)]
            endpoint: None,
            #[cfg(test)]
            refuse_start: false,
        }
    }
}

use crate::iax::gateway_inbound_lease::{GroupLease, LeaseExecutor, OrderedEdit};
use tokio::sync::mpsc;
struct Listeners {
    runtime: tokio::runtime::Runtime,
    grouped: grouped_transport::Transport,
    sdk: gateway_pcm::Sdk,
    reactor: LeaseExecutor,
    slices: Vec<GroupLease>,
    edits: mpsc::Receiver<OrderedEdit>,
    edit_sender: mpsc::Sender<OrderedEdit>,
}

fn open_transport(config: &NetworkAccess) -> std::io::Result<Listeners> {
    #[cfg(test)]
    if config.refuse_start {
        return Err(std::io::Error::other("fixture transport startup failure"));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let reactor = LeaseExecutor::new()?;
    let (edit_sender, edits) = mpsc::channel(16);
    let grouped = grouped_transport::Transport::new(config.station);
    #[cfg(test)]
    let grouped = {
        let mut grouped = grouped;
        if let Some(endpoint) = config.endpoint.clone() {
            grouped.use_fixture(endpoint);
        }
        grouped
    };
    Ok(Listeners {
        runtime,
        grouped,
        sdk: config.sdk.clone(),
        reactor,
        slices: Vec::new(),
        edits,
        edit_sender,
    })
}

impl Drop for Listeners {
    fn drop(&mut self) {
        self.slices.clear();
        self.runtime.block_on(self.grouped.close());
    }
}

fn prepare_transport(_: &mut Listeners, job: &Selection) -> Result<(), ()> {
    grouped_transport::selection(job.attempt, job.basis, &job.next)
        .map(|_| ())
        .map_err(|_| ())
}
fn apply_transport(listeners: &mut Listeners, _: &Shared, job: &Selection) -> Result<(), ()> {
    listeners
        .runtime
        .block_on(listeners.grouped.apply(job))
        .map_err(|_| ())?
        .then_some(())
        .ok_or(())
}
fn publish_transport(listeners: &mut Listeners, job: &Selection) -> Result<(), ()> {
    listeners
        .runtime
        .block_on(listeners.grouped.publish(job.attempt))
        .map_err(|_| ())
}
fn reverse_transport(listeners: &mut Listeners, job: &Selection) -> Result<(), ()> {
    listeners
        .runtime
        .block_on(listeners.grouped.reverse(job))
        .map_err(|_| ())
}
fn finish_transport(listeners: &mut Listeners, job: &Selection) -> Result<(), ()> {
    listeners
        .runtime
        .block_on(listeners.grouped.finish(job.attempt))
        .map_err(|_| ())
}
fn poll_transport(
    listeners: &mut Listeners,
    shared: &Arc<Shared>,
    callbacks: Option<abi::rptadv_asl_admission_v1>,
) {
    listeners.slices.retain(GroupLease::current);
    if let Ok(edit) = listeners.edits.try_recv() {
        if listeners
            .runtime
            .block_on(listeners.grouped.edit(edit))
            .is_err()
        {
            listeners.slices.clear();
        }
        return;
    }
    if let Some(callbacks) = callbacks {
        match listeners.runtime.block_on(listeners.grouped.poll(
            &listeners.sdk,
            shared,
            callbacks,
            &listeners.reactor,
            listeners.edit_sender.clone(),
        )) {
            Ok(Some(lease)) => listeners.slices.push(lease),
            Ok(None) => {}
            Err(_) => listeners.slices.clear(),
        }
    }
}
include!("../../../peer-support/frontend/managed_asl.rs");

#[cfg(test)]
mod request_tests {
    use super::*;

    #[test]
    fn originate_refuses_an_unselected_route_without_generic_fallback() {
        unsafe extern "C" fn expired(_: *mut c_void) -> u32 {
            0
        }
        let mut host = HostServicesOwner::new(None).unwrap();
        host.context.asl = Some(Frontend {
            shared: Arc::new(Shared {
                state: Default::default(),
                wake: Condvar::new(),
                network: grouped_fixture::config(),
            }),
            thread: None,
        });
        let ctx = host.descriptor().context;
        let id = identity(Authority {
            station: [1; 16],
            account: [2; 16],
            port: NonZeroU16::new(4569).unwrap(),
            wire: NonZeroU64::new(716703).unwrap(),
            generation: NonZeroU64::MIN,
        });
        let span = |s: &str| abi::rptadv_peer_bytes_v1 {
            data: s.as_ptr(),
            length: s.len(),
        };
        let endpoint = span("127.0.0.1:4569");
        let remote = span("716701");
        // The unconfigured host has no dial owner. The callback cannot start any socket.
        let dial = |id, remote, endpoint, maximum, out| unsafe {
            OPERATIONS.originate.unwrap()(
                ctx,
                id,
                remote,
                endpoint,
                maximum,
                Some(expired),
                ptr::null_mut(),
                out,
            )
        };
        assert_eq!(dial(&id, remote, endpoint, 1, ptr::null_mut()), -1);
        let mut out = ptr::dangling_mut();
        assert_eq!(dial(ptr::null(), remote, endpoint, 1, &mut out), -1);
        assert!(out.is_null());
        for candidate in [
            abi::rptadv_asl_identity_v1 { reserved: 1, ..id },
            abi::rptadv_asl_identity_v1 {
                station_uuid: [0; 16],
                ..id
            },
            abi::rptadv_asl_identity_v1 {
                account_uuid: [0; 16],
                ..id
            },
        ] {
            let mut observed = u32::MAX;
            assert_eq!(unsafe { observe(ctx, &candidate, &mut observed) }, -1);
            assert_eq!(observed, 0);
        }
        assert_eq!(unsafe { observe(ctx, &id, ptr::null_mut()) }, -1);

        let long = "7".repeat(129);
        for (label, address, maximum) in [
            (remote, endpoint, 0),
            (remote, span("127.0.0.1:0"), 1),
            (span(""), endpoint, 1),
            (span(&long[..64]), endpoint, 1),
            (span(&long), endpoint, 1),
            (span("node"), endpoint, 1),
            (
                abi::rptadv_peer_bytes_v1 {
                    data: ptr::null(),
                    length: 1,
                },
                endpoint,
                1,
            ),
            (remote, endpoint, 1),
        ] {
            let mut out = ptr::dangling_mut();
            assert_eq!(dial(&id, label, address, maximum, &mut out), -1);
            assert!(out.is_null());
        }
    }
}

#[cfg(test)]
mod ordered_owner_regression {
    use super::*;

    #[test]
    fn grouped_owner_completes_edit_when_listener_was_lost() {
        use crate::iax::gateway_inbound_lease::local_ordered_edit_for_test;

        let network = grouped_fixture::config();
        let shared = Arc::new(Shared {
            state: Default::default(),
            wake: Condvar::new(),
            network: network.clone(),
        });
        let mut listeners = open_transport(&network).unwrap();
        let (edit, receipt, lifetime, task) = listeners
            .runtime
            .block_on(local_ordered_edit_for_test(uuid::Uuid::new_v4()));
        assert!(edit.current());
        assert_eq!(receipt.applied(), None);
        assert!(listeners.grouped.take_listener().is_none());
        listeners
            .edit_sender
            .try_send(edit)
            .unwrap_or_else(|_| panic!("edit queue closed"));
        // The forwarding lease was still live, but the group no longer has
        // a listener to apply its request. The real owner must retire it.
        poll_transport(&mut listeners, &shared, None);
        assert_eq!(receipt.applied(), Some(false));
        assert!(listeners.edits.try_recv().is_err());
        assert!(listeners.slices.is_empty());
        assert!(listeners.grouped.take_listener().is_none());
        drop(lifetime);
        task.abort();
    }
}

//! Verify the real frontend account transaction, generation and peer ownership.
use super::host_abi;
use rptadv_peer_support::echolink::abi as echo;
use std::{ffi::c_void, mem::size_of, ptr};

pub(crate) fn check(host: &host_abi::rptadv_host_services_v11, wire: u32, prepare_drain: bool) {
    let group = unsafe { host.managed_echo_provider.as_ref() }.unwrap();
    let begin = |basis, attempt| unsafe { group.begin.unwrap()(host.context, basis, attempt) };
    let phase = |attempt, phase| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let code = unsafe { group.step.unwrap()(host.context, attempt, phase) };
            if code != 1 {
                break code;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    };
    type Row = host_abi::rptadv_managed_echo_row_v1;
    type Edit = fn(&mut Row, &mut echo::AccountConfig);
    let stage_row = |attempt, wire, role, account, credential, edit: Edit| {
        let mut config = echo::AccountConfig {
            enabled: 1,
            node_number: wire,
            local_node: echo::ByteSpan {
                data: b"524950".as_ptr(),
                length: 6,
            },
            ..Default::default()
        };
        let mut row: host_abi::rptadv_managed_echo_row_v1 = unsafe { std::mem::zeroed() };
        row.struct_size = size_of::<host_abi::rptadv_managed_echo_row_v1>() as u32;
        row.abi_version = 1;
        row.station_uuid = [1; 16];
        row.account_uuid = [account; 16];
        row.credential_version = [credential; 16];
        row.local_label = 524950;
        row.minimum_ms = 20;
        row.initial_ms = 40;
        row.maximum_ms = 100;
        row.role = role;
        row.directory_password = host_abi::rptadv_peer_bytes_v1 {
            data: b"fixture".as_ptr(),
            length: 7,
        };
        edit(&mut row, &mut config);
        row.settings = ptr::from_ref(&config).cast();
        unsafe { group.row.unwrap()(host.context, attempt, &row) }
    };
    let stage = |attempt, wire, role, account, credential| {
        stage_row(attempt, wire, role, account, credential, |_, _| {})
    };
    let observe_status = group.observe.unwrap();
    let context = host.context.expose_provenance();
    let observe = |account| {
        let mut o: host_abi::rptadv_managed_echo_status_v1 = unsafe { std::mem::zeroed() };
        o.struct_size = size_of::<host_abi::rptadv_managed_echo_status_v1>() as u32;
        o.abi_version = 1;
        let result = unsafe {
            observe_status(
                ptr::with_exposed_provenance_mut(context),
                [1; 16].as_ptr(),
                [account; 16].as_ptr(),
                524950,
                &mut o,
            )
        };
        (result, o.generation)
    };
    assert_eq!(begin(0, 1), 0);
    assert_eq!(stage(1, 9, 4, 4, 4), -1, "a replacement needs an incumbent");
    assert_eq!(stage(1, 42, 1, 2, 3), 0);
    assert_eq!(stage(1, 9, 1, 4, 4), -1, "one staged addition per station");
    assert_eq!(phase(1, 2), -1, "a dormant addition cannot publish");
    assert_eq!(phase(1, 1), -1);
    assert_eq!(phase(1, 4), -1, "failed apply still requires reversal");
    assert_eq!(phase(1, 3), 0);
    assert_eq!(phase(1, 4), 0);
    assert_eq!(observe(2).0, -1);
    assert_eq!(begin(0, 1), -1, "an aborted attempt cannot be reused");

    let original_wire = 8;
    assert_eq!(begin(0, 2), 0);
    assert_eq!(stage(2, original_wire, 1, 2, 3), 0);
    for step in [1, 2, 4] {
        assert_eq!(phase(2, step), 0);
    }
    assert_eq!(observe(2), (0, 4));

    // A same-account update briefly withdraws observations and keeps its generation.
    assert_eq!(begin(2, 3), 0);
    assert_eq!(begin(2, 4), -1);
    for (attempt, role, account, credential) in
        [(2, 2, 2, 3), (3, 0, 2, 3), (3, 2, 0, 3), (3, 2, 2, 0)]
    {
        assert_eq!(stage(attempt, original_wire, role, account, credential), -1);
        assert_eq!(observe(2), (0, 4));
    }
    for edit in [
        (|row: &mut Row, _: &mut echo::AccountConfig| row.abi_version = 0) as Edit,
        |row, _| row.struct_size = 8,
        |row, _| row.local_label = 0,
        |row, _| row.local_label = 524951,
        |row, _| row.directory_password.length = 0,
        |_, config| config.abi_version = 0,
        |_, config| config.struct_size = 8,
    ] {
        assert_eq!(stage_row(3, original_wire, 2, 2, 3, edit), -1);
        assert_eq!(observe(2), (0, 4));
    }
    // These otherwise valid rows cannot borrow or overwrite the incumbent's ownership.
    for (role, account, credential) in [
        (1, 2, 3), // Added to an already occupied station.
        (2, 2, 4), // Live edit from another credential generation.
        (3, 2, 4), // Backup from another credential generation.
        (4, 2, 3), // An unchanged owner is a live edit, not a replacement.
        (4, 4, 4), // A changed owner requires a backup first.
    ] {
        assert_eq!(stage(3, original_wire, role, account, credential), -1);
    }
    assert_eq!(observe(2), (0, 4));
    assert_eq!(stage(3, original_wire, 2, 2, 3), 0);
    assert_eq!(stage(3, original_wire, 2, 2, 3), -1);
    assert_eq!(
        stage(3, original_wire, 3, 2, 3),
        -1,
        "the live row already owns this edit"
    );
    assert_eq!(phase(3, 0), -1);
    assert_eq!(phase(3, 1), 0);
    assert_eq!(stage(3, original_wire, 2, 2, 3), -1, "apply closes staging");
    assert_eq!(observe(2).0, -1);
    for step in [2, 4] {
        assert_eq!(phase(3, step), 0);
    }
    assert_eq!(observe(2), (0, 4));

    // A failed live exchange leaves its prior generation available after rollback.
    assert_eq!(begin(2, 4), -1);
    assert_eq!(begin(3, 4), 0);
    assert_eq!(phase(3, 1), -1);
    assert_eq!(stage(4, 42, 2, 2, 3), 0);
    assert_eq!(phase(4, 1), -1);
    assert_eq!(observe(2).0, -1);
    for step in [3, 4] {
        assert_eq!(phase(4, step), 0);
    }
    assert_eq!(observe(2), (0, 4));

    // Reversing an applied same-wire exchange restores the old native owner
    // and leaves the last committed transaction as the basis.
    let provider = unsafe { libloading::Library::new("librptadv_echolink.so.1") }.unwrap();
    let fault =
        unsafe { provider.get::<unsafe extern "C" fn(usize)>(b"fixture_record_fault\0") }.unwrap();
    unsafe { fault(39) };
    let refusal = observe(2);
    unsafe { fault(0) };
    assert_eq!(refusal, (-1, 0));
    assert_eq!(observe(2), (0, 4));
    let updates =
        unsafe { provider.get::<unsafe extern "C" fn() -> usize>(b"fixture_update_count\0") }
            .unwrap();
    let before = unsafe { updates() };
    assert_eq!(begin(3, 5), 0);
    assert_eq!(stage(5, original_wire, 2, 2, 3), 0);
    assert_eq!(phase(5, 1), 0);
    assert_eq!(unsafe { updates() }, before + 1);
    assert_eq!(observe(2).0, -1);
    assert_eq!(phase(5, 2), 0);
    assert_eq!(phase(5, 3), 0);
    assert_eq!(unsafe { updates() }, before + 2);
    assert_eq!(observe(2).0, -1);
    assert_eq!(phase(5, 4), 0);
    assert_eq!(observe(2), (0, 4));

    for (attempt, replacement_wire, rollback) in [(6, 9, true), (7, wire, false)] {
        assert_eq!(begin(3, attempt), 0);
        assert_eq!(stage(attempt, original_wire, 3, 2, 3), 0);
        assert_eq!(
            stage(attempt, original_wire, 3, 2, 3),
            -1,
            "one backup per station"
        );
        assert_eq!(
            stage(attempt, original_wire, 2, 2, 3),
            -1,
            "the backup reserves a replacement"
        );
        assert_eq!(stage(attempt, replacement_wire, 4, 4, 4), 0);
        assert_eq!(
            stage(attempt, 9, 4, 4, 4),
            -1,
            "one replacement per station"
        );
        assert_eq!(observe(2), (0, 4));
        assert_eq!(observe(4).0, -1);

        let finish = || {
            for step in [1, 2] {
                assert_eq!(phase(attempt, step), 0);
                assert_eq!(observe(2).0, -1);
                assert_eq!(observe(4).0, -1);
            }
            if rollback {
                assert_eq!(phase(attempt, 3), 0);
            }
            assert_eq!(phase(attempt, 4), 0);
        };
        if rollback {
            // Rollback republishes the same logical account and generation from the backup.
            // A copied observation from the retired native owner must still be rejected.
            assert_eq!(
                observe_across_replacement(&provider, || observe(2), finish),
                (-1, 0),
            );
        } else {
            finish();
        }
        let (selected, withdrawn) = if rollback { (2, 4) } else { (4, 2) };
        assert_eq!(observe(selected), (0, 4));
        assert_eq!(observe(withdrawn).0, -1);
    }

    // The selected station can really dial the native fixture after publication.
    unsafe extern "C" fn current(_: *mut c_void) -> u32 {
        1
    }
    let local = c"01010101-0101-0101-0101-010101010101";
    unsafe extern "C" fn credit(context: *mut c_void) -> u32 {
        let left = unsafe { &*context.cast::<std::sync::atomic::AtomicUsize>() };
        u32::from(
            left.fetch_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |n| n.checked_sub(1),
            )
            .is_ok(),
        )
    }
    for count in [0, 1] {
        let value = std::sync::atomic::AtomicUsize::new(count);
        let mut peer = ptr::null_mut();
        let result = unsafe {
            host.peer_dial.unwrap()(
                host.context,
                c"EchoLink/4294967295".as_ptr(),
                19,
                local.as_ptr(),
                36,
                960,
                Some(credit),
                ptr::from_ref(&value).cast_mut().cast(),
                &mut peer,
            )
        };
        assert_eq!(result, -1);
        assert!(peer.is_null());
    }
    let mut peer = ptr::null_mut();
    assert_eq!(
        unsafe {
            host.peer_dial.unwrap()(
                host.context,
                c"EchoLink/4294967295".as_ptr(),
                19,
                local.as_ptr(),
                36,
                960,
                Some(current),
                ptr::null_mut(),
                &mut peer,
            )
        },
        0
    );
    assert!(!peer.is_null());
    unsafe { host.peer_destroy.unwrap()(host.context, peer) };

    if prepare_drain {
        // Cancel a dormant edit before apply. The last committed basis remains selected.
        assert_eq!(begin(7, 8), 0);
        assert_eq!(stage(8, wire, 2, 4, 4), 0);
        assert_eq!(phase(8, 4), 0);
        assert_eq!(observe(4), (0, 4));
        assert_eq!(begin(7, 9), 0);
        assert_eq!(stage(9, wire, 2, 4, 4), 0);
        assert_eq!(observe(4), (0, 4));
    }
}

fn observe_across_replacement(
    provider: &libloading::Library,
    observe: impl FnOnce() -> (i32, u64) + Send,
    publish_replacement: impl FnOnce(),
) -> (i32, u64) {
    use std::{
        cell::Cell,
        sync::mpsc::{self, Receiver, SyncSender},
        thread,
        time::Duration,
    };

    const TIMEOUT: Duration = Duration::from_secs(5);
    struct Gate {
        copied: SyncSender<()>,
        resume: Receiver<()>,
        released: Cell<bool>,
    }
    unsafe extern "C" fn after_copy(context: *mut c_void) {
        // SAFETY: The observer lends this gate on the same thread for its native read.
        let gate = unsafe { &*context.cast::<Gate>() };
        if gate.copied.send(()).is_ok() {
            gate.released.set(gate.resume.recv_timeout(TIMEOUT).is_ok());
        }
    }

    let install = unsafe {
        provider.get::<unsafe extern "C" fn(unsafe extern "C" fn(*mut c_void), *mut c_void)>(
            b"fixture_on_account_observe\0",
        )
    }
    .unwrap();
    thread::scope(|scope| {
        let (copied, observing) = mpsc::sync_channel(1);
        let (resume, release) = mpsc::sync_channel(1);
        let observation = scope.spawn(move || {
            let gate = Gate {
                copied,
                resume: release,
                released: Cell::new(false),
            };
            // SAFETY: The hook runs once on this thread while the gate remains live.
            unsafe { install(after_copy, ptr::from_ref(&gate).cast_mut().cast()) };
            let observed = observe();
            assert!(gate.released.get(), "observation was not resumed");
            observed
        });
        observing
            .recv_timeout(TIMEOUT)
            .expect("provider did not copy the status");
        publish_replacement();
        resume.send(()).expect("observer left before publication");
        observation.join().unwrap()
    })
}

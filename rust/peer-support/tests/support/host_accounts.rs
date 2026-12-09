//! Verify the real frontend account transaction, generation and peer ownership.
use super::host_abi;
use rptadv_peer_support::echolink::abi as echo;
use std::{ffi::c_void, mem::size_of, ptr};

pub(crate) fn check(
    host: &host_abi::rptadv_host_services_v11,
    wire: u32,
    prepare_drain: bool,
    exercise_recovery: bool,
    incoming_calls: impl Fn() -> usize,
) {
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
    enum Edit {
        Row(fn(&mut Row)),
        Config(fn(&mut echo::AccountConfig)),
    }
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
        if let Edit::Config(edit) = edit {
            edit(&mut config);
        }
        let configs = [config, echo::AccountConfig::default()];
        row.settings = configs.as_ptr().cast();
        if let Edit::Row(edit) = edit {
            edit(&mut row);
        }
        unsafe { group.row.unwrap()(host.context, attempt, &row) }
    };
    let stage = |attempt, wire, role, account, credential| {
        stage_row(attempt, wire, role, account, credential, Edit::Row(|_| {}))
    };
    let observe_status = group.observe.unwrap();
    let context = host.context.expose_provenance();
    type Status = host_abi::rptadv_managed_echo_status_v1;
    let observe_into = |station, account, label, out| unsafe {
        observe_status(
            ptr::with_exposed_provenance_mut(context),
            station,
            account,
            label,
            out,
        )
    };
    let status_size = size_of::<Status>() as u32;
    let observe = |account| {
        let mut o: Status = unsafe { std::mem::zeroed() };
        o.struct_size = status_size;
        o.abi_version = 1;
        let result = observe_into([1; 16].as_ptr(), [account; 16].as_ptr(), 524950, &mut o);
        (result, o.generation)
    };
    let provider = unsafe { libloading::Library::new("librptadv_echolink.so.1") }.unwrap();
    let fault =
        unsafe { provider.get::<unsafe extern "C" fn(usize)>(b"fixture_record_fault\0") }.unwrap();
    assert_eq!(begin(0, 1), 0);
    unsafe { fault(82) };
    let refused = stage(1, 42, 1, 2, 3);
    unsafe { fault(0) };
    assert_eq!(
        refused, -1,
        "a provider that cannot open leaves staging retryable"
    );
    assert_eq!(observe(2).0, -1);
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
    check_published_incoming(&provider, incoming_calls);

    // Rejected observations never overwrite the caller's generation.
    let station = [1u8; 16];
    let account = [2u8; 16];
    let (station, account) = (station.as_ptr(), account.as_ptr());
    let mut outputs: [Status; 2] = std::array::from_fn(|_| unsafe { std::mem::zeroed() });
    outputs[0].generation = u64::MAX;
    // The offset address has a full record of backing storage, but is unaligned.
    let unaligned = outputs.as_mut_ptr().wrapping_byte_add(1);
    for output in [ptr::null_mut(), unaligned] {
        assert_eq!(observe_into(station, account, 524950, output), -1);
    }
    assert_eq!(outputs[0].generation, u64::MAX);
    for (station, account, label, size, version) in [
        (ptr::null(), account, 524950, status_size, 1),
        (station, ptr::null(), 524950, status_size, 1),
        (station, account, 524951, status_size, 1),
        (station, account, 524950, status_size - 1, 1),
        (station, account, 524950, status_size, 2),
    ] {
        let mut out: Status = unsafe { std::mem::zeroed() };
        out.struct_size = size;
        out.abi_version = version;
        out.generation = u64::MAX;
        assert_eq!(observe_into(station, account, label, &mut out), -1);
        assert_eq!(out.generation, u64::MAX);
        assert_eq!(observe(2), (0, 4));
    }

    // A same-account update briefly withdraws observations and keeps its generation.
    assert_eq!(begin(2, 3), 0);
    assert_eq!(begin(2, 4), -1);
    for (attempt, role, account, credential) in
        [(2, 2, 2, 3), (3, 0, 2, 3), (3, 2, 0, 3), (3, 2, 2, 0)]
    {
        assert_eq!(stage(attempt, original_wire, role, account, credential), -1);
        assert_eq!(observe(2), (0, 4));
    }
    let rows: [Row; 2] = std::array::from_fn(|_| unsafe { std::mem::zeroed() });
    for input in [ptr::null(), rows.as_ptr().wrapping_byte_add(1)] {
        // SAFETY: These inputs must be refused before reading a row header.
        assert_eq!(unsafe { group.row.unwrap()(host.context, 3, input) }, -1);
    }
    for edit in [
        Edit::Row(|row| row.abi_version = 0),
        Edit::Row(|row| row.struct_size = 8),
        Edit::Row(|row| row.station_uuid = [0; 16]),
        Edit::Row(|row| row.local_label = 0),
        Edit::Row(|row| row.local_label = 524951),
        Edit::Row(|row| row.directory_password.length = 0),
        Edit::Row(|row| {
            static OVER_LIMIT: [u8; 4097] = [b'x'; 4097];
            row.directory_password.data = OVER_LIMIT.as_ptr();
            row.directory_password.length = OVER_LIMIT.len();
        }),
        Edit::Row(|row| row.directory_password.data = ptr::null()),
        Edit::Row(|row| row.settings = ptr::null()),
        Edit::Row(|row| row.settings = row.settings.wrapping_byte_add(1)),
        Edit::Row(|row| row.minimum_ms = 60), // Exceeds the initial 40 ms.
        Edit::Config(|config| config.abi_version = 0),
        Edit::Config(|config| config.struct_size = 8),
        Edit::Config(|config| {
            static OVER_LIMIT: [u8; 33] = [b'1'; 33];
            config.local_node = echo::ByteSpan {
                data: OVER_LIMIT.as_ptr(),
                length: OVER_LIMIT.len(),
            };
        }),
        Edit::Config(|config| config.local_node.data = ptr::null()),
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
    if exercise_recovery {
        // An aggregate rollback can arrive while the Apply receipt is still pending.
        assert_eq!(unsafe { group.step.unwrap()(host.context, 5, 1) }, 1);
    } else {
        assert_eq!(phase(5, 1), 0);
        assert_eq!(unsafe { updates() }, before + 1);
        assert_eq!(observe(2).0, -1);
        assert_eq!(phase(5, 2), 0);
    }
    assert_eq!(phase(5, 3), 0);
    assert_eq!(unsafe { updates() }, before + 2);
    assert_eq!(observe(2).0, -1);
    assert_eq!(phase(5, 4), 0);
    assert_eq!(observe(2), (0, 4));

    unsafe extern "C" fn current(_: *mut c_void) -> u32 {
        1
    }
    let local = c"01010101-0101-0101-0101-010101010101";
    let dial = |current, context| {
        let mut peer = ptr::null_mut();
        let result = unsafe {
            host.peer_dial.unwrap()(
                host.context,
                c"EchoLink/4294967295".as_ptr(),
                19,
                local.as_ptr(),
                36,
                960,
                current,
                context,
                &mut peer,
            )
        };
        (result, peer)
    };
    let dial_current = || {
        let (result, peer) = dial(Some(current), ptr::null_mut());
        assert_eq!(result, 0);
        assert!(!peer.is_null());
        peer
    };
    let peer_generation = |peer| {
        let mut info: host_abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
        info.struct_size = size_of::<host_abi::rptadv_peer_info_v1>() as u32;
        info.abi_version = 1;
        let result = unsafe { host.peer_info.unwrap()(host.context, peer, &mut info) };
        (result, info.account_generation)
    };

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

        if exercise_recovery {
            let count = unsafe {
                provider.get::<unsafe extern "C" fn() -> usize>(b"fixture_stop_rejections\0")
            }
            .unwrap();
            let before = unsafe { count() };
            // Replacement cannot start until the incumbent has actually stopped.
            unsafe { fault(80) };
            let result = phase(attempt, 1);
            unsafe { fault(0) };
            assert_eq!(result, -1);
            assert_eq!(unsafe { count() }, before + 1);
            assert_eq!(phase(attempt, 3), -1);
            assert_eq!(phase(attempt, 4), -1);
            assert_eq!(observe(2).0, -1);
            assert_eq!(observe(4).0, -1);
            return;
        }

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
            let old_peer = dial_current();
            assert_eq!(peer_generation(old_peer), (0, 4));
            assert_eq!(
                observe_across_replacement(&provider, || observe(2), finish),
                (-1, 0),
            );
            let retired = peer_generation(old_peer);
            unsafe { host.peer_destroy.unwrap()(host.context, old_peer) };
            assert_eq!(retired, (-1, 0));

            let restored_peer = dial_current();
            let restored = peer_generation(restored_peer);
            unsafe { host.peer_destroy.unwrap()(host.context, restored_peer) };
            assert_eq!(restored, (0, 4));
        } else {
            finish();
        }
        let (selected, withdrawn) = if rollback { (2, 4) } else { (4, 2) };
        assert_eq!(observe(selected), (0, 4));
        assert_eq!(observe(withdrawn).0, -1);
    }

    // The selected station can really dial the native fixture after publication.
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
        let (result, peer) = dial(Some(credit), ptr::from_ref(&value).cast_mut().cast());
        assert_eq!(result, -1);
        assert!(peer.is_null());
    }
    let peer = dial_current();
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

/// Compare native validation, product delivery, and QSO reclamation after publication.
fn check_published_incoming(provider: &libloading::Library, incoming_calls: impl Fn() -> usize) {
    let offer = unsafe {
        provider.get::<unsafe extern "C" fn(u32) -> u32>(b"fixture_offer_published_peer\0")
    }
    .unwrap();
    let validations = unsafe {
        provider.get::<unsafe extern "C" fn() -> usize>(b"fixture_pending_validations\0")
    }
    .unwrap();
    let peers =
        unsafe { provider.get::<unsafe extern "C" fn() -> usize>(b"fixture_peers\0") }.unwrap();
    for (scenario, validation_count, delivery_count) in [
        (1, 1, 0), // The provider has advanced beyond the published account generation.
        (2, 2, 0), // The peer leaves after the initial claim but before final validation.
        (0, 2, 1), // A subsequent current QSO still reaches the product.
    ] {
        assert_eq!(unsafe { peers() }, 0);
        let before_validations = unsafe { validations() };
        let before_deliveries = incoming_calls();
        assert_eq!(unsafe { offer(scenario) }, 1, "scenario {scenario}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while unsafe { peers() } != 0 {
            assert!(std::time::Instant::now() < deadline, "scenario {scenario}");
            std::thread::yield_now();
        }
        assert_eq!(
            unsafe { validations() },
            before_validations + validation_count
        );
        assert_eq!(incoming_calls(), before_deliveries + delivery_count);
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

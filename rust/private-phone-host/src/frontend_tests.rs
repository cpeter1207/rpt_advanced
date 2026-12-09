use super::*;
use crate::selection::NativePaths;
use std::{path::PathBuf, sync::Arc};

struct Fixture;

unsafe impl Frontend for Fixture {
    unsafe fn host<'a>(context: *mut c_void) -> Option<&'a PhoneHost> {
        // All calls below borrow the PhoneHost constructed by idle_host.
        unsafe { context.cast::<PhoneHost>().as_ref() }
    }

    unsafe fn call<'a>(_: *mut c_void) -> Option<&'a PrivateCall> {
        // The idle fixture never opens a dialog.
        None
    }

    fn wrap(_: PrivateCall) -> *mut c_void {
        unreachable!("no dialog in the idle frontend")
    }

    unsafe fn discard(_: *mut c_void) {
        unreachable!("no dialog in the idle frontend")
    }
}

fn idle_host() -> PhoneHost {
    PhoneHost::new(
        NativePaths {
            sip: PathBuf::new(),
            jitter: PathBuf::new(),
            iax: PathBuf::new(),
            g711: PathBuf::new(),
        },
        Arc::new(|_| panic!("idle frontend received a call")),
    )
}

fn span(value: &[u8]) -> abi::rptadv_peer_bytes_v1 {
    abi::rptadv_peer_bytes_v1 {
        data: value.as_ptr(),
        length: value.len(),
    }
}

#[test]
fn frontend_preflights_buffer_extents_and_handle_alignment() {
    fn check<T>() {
        let limit = isize::MAX as usize / size_of::<T>();
        assert_eq!(validate_extent::<T>(0, 0), Ok(()));
        assert_eq!(validate_extent::<T>(0, limit), Ok(()));
        assert_eq!(validate_extent::<T>(0, limit + 1), Err(Error::Input));
        let last = usize::MAX - size_of::<T>();
        assert_eq!(validate_extent::<T>(last, 1), Ok(()));
        assert_eq!(validate_extent::<T>(last + 1, 1), Err(Error::Input));
    }

    check::<abi::rptadv_phone_account_v1>();
    check::<f32>();
    check::<u8>();
    let mut output: *mut c_void = ptr::null_mut();
    let aligned = ptr::from_mut(&mut output);
    let unaligned = aligned.cast::<u8>().wrapping_add(1).cast();
    assert!(can_write_handle(aligned));
    assert!(!can_write_handle(unaligned));
    assert!(!can_write_handle(ptr::null_mut()));
}

#[test]
fn the_call_clock_rejects_negative_or_overflowing_native_time_values() {
    unsafe extern "C" fn unavailable() -> u64 {
        0
    }
    assert!(matches!(media_clock_reader(unavailable), Err(Error::Input)));
    assert_eq!(
        read_clock(|sample| {
            sample.tv_sec = 1;
            -1
        }),
        0,
        "a failed clock read must never publish a partial sample"
    );

    for (tv_sec, tv_nsec, expected) in [
        (1, 2, 1_000_000_002),
        (-1, 0, 0),
        (0, -1, 0),
        (1, 1_000_000_000, 0),
        (libc::time_t::MAX, 0, 0),
    ] {
        assert_eq!(time_value_ns(libc::timespec { tv_sec, tv_nsec }), expected);
    }
}

#[test]
fn private_account_prepare_rejects_unsupported_rows_and_clears_the_ticket() {
    let mut host = idle_host();
    let context = ptr::from_mut(&mut host).cast();
    let prepare = operations::<Fixture>().prepare.unwrap();
    let expected_size = size_of::<abi::rptadv_phone_account_v1>() as u32;
    let account = abi::rptadv_phone_account_v1 {
        struct_size: expected_size,
        abi_version: 1,
        port_uuid: [1; 16],
        account_uuid: [2; 16],
        generation: 7,
        protocol: 1,
        port: 5060,
        server: span(b"127.0.0.1"),
        username: span(b"desk"),
        credential: span(b"fixture-only"),
        jitter_minimum_ms: 20,
        jitter_initial_ms: 40,
        jitter_maximum_ms: 100,
        reserved: 0,
    };
    let nonempty_credential = [b'x'; 4097];
    let missing_credential = abi::rptadv_peer_bytes_v1 {
        data: ptr::null(),
        length: 1,
    };
    let cases = [
        (
            "old size",
            abi::rptadv_phone_account_v1 {
                struct_size: expected_size - 1,
                ..account
            },
        ),
        (
            "unsupported version",
            abi::rptadv_phone_account_v1 {
                abi_version: 0,
                ..account
            },
        ),
        (
            "reserved field",
            abi::rptadv_phone_account_v1 {
                reserved: 1,
                ..account
            },
        ),
        (
            "unsupported protocol",
            abi::rptadv_phone_account_v1 {
                protocol: 0,
                ..account
            },
        ),
        (
            "empty server",
            abi::rptadv_phone_account_v1 {
                server: span(b""),
                ..account
            },
        ),
        (
            "missing credential",
            abi::rptadv_phone_account_v1 {
                credential: missing_credential,
                ..account
            },
        ),
        (
            "oversized credential",
            abi::rptadv_phone_account_v1 {
                credential: span(&nonempty_credential),
                ..account
            },
        ),
        (
            "invalid encoded username",
            abi::rptadv_phone_account_v1 {
                username: span(b"\xff"),
                ..account
            },
        ),
        (
            "invalid port",
            abi::rptadv_phone_account_v1 {
                port: 65_536,
                ..account
            },
        ),
        (
            "invalid jitter order",
            abi::rptadv_phone_account_v1 {
                jitter_minimum_ms: 101,
                ..account
            },
        ),
    ];
    for (label, row) in cases {
        // A failed prepare must clear this output without leaving a ticket live.
        let mut ticket = context;
        assert_eq!(
            unsafe { prepare(context, &row, 1, &mut ticket) },
            -1,
            "{label}"
        );
        assert!(ticket.is_null(), "{label}");
    }
    let mut ticket = context;
    assert_eq!(unsafe { prepare(context, ptr::null(), 1, &mut ticket) }, -1);
    assert!(ticket.is_null());
    assert_eq!(
        unsafe { prepare(ptr::null_mut(), &account, 1, &mut ticket) },
        -1
    );
    assert!(ticket.is_null());
}

#[test]
fn private_dial_rejects_missing_generation_or_audio_capacity_and_leaves_no_handle() {
    let mut host = idle_host();
    let context = ptr::from_mut(&mut host).cast();
    let callbacks = operations::<Fixture>();
    let begin = callbacks.begin.unwrap();
    let cancel = callbacks.cancel.unwrap();
    let poll = callbacks.poll.unwrap();
    let port = [1; 16];
    let account = [2; 16];

    // Beginning a call requires storage for the returned owner.
    assert_eq!(
        unsafe {
            begin(
                context,
                port.as_ptr(),
                account.as_ptr(),
                7,
                span(b"741"),
                160,
                ptr::null_mut(),
            )
        },
        -1
    );
    for (generation, maximum_frames) in [(0, 160), (7, 0)] {
        let mut pending = context;
        assert_eq!(
            unsafe {
                begin(
                    context,
                    port.as_ptr(),
                    account.as_ptr(),
                    generation,
                    span(b"741"),
                    maximum_frames,
                    &mut pending,
                )
            },
            -1
        );
        assert!(pending.is_null());
        unsafe { cancel(context, pending) };
        assert_eq!(
            unsafe { poll(context, pending, ptr::null_mut(), ptr::null_mut()) },
            -1
        );
    }
}

#[test]
fn private_phone_observation_and_clock_check_output_headers() {
    let mut host = idle_host();
    let context = ptr::from_mut(&mut host).cast();
    let callbacks = operations::<Fixture>();
    let observe = callbacks.observe.unwrap();
    let port = [1u8; 16];
    let account = [2u8; 16];
    let size = size_of::<abi::rptadv_phone_account_status_v1>() as u32;
    let mut status = abi::rptadv_phone_account_status_v1 {
        struct_size: size - 1,
        abi_version: 1,
        generation: 99,
        state: 3,
        reserved: 0,
    };
    assert_eq!(
        unsafe { observe(context, port.as_ptr(), account.as_ptr(), 7, ptr::null_mut()) },
        -1
    );
    assert_eq!(
        unsafe { observe(context, port.as_ptr(), account.as_ptr(), 7, &mut status) },
        -1
    );
    status.struct_size = size;
    status.abi_version = 0;
    assert_eq!(
        unsafe { observe(context, port.as_ptr(), account.as_ptr(), 7, &mut status) },
        -1
    );
    status.abi_version = 1;
    assert_eq!(
        unsafe { observe(context, ptr::null(), account.as_ptr(), 7, &mut status) },
        -1
    );
    assert_eq!(
        unsafe { observe(context, port.as_ptr(), ptr::null(), 7, &mut status) },
        -1
    );
    assert_eq!((status.generation, status.state), (99, 3));

    // A retained, withdrawn account exposes its state without an active generation.
    for (state, generation) in [(0, 0), (1, 1), (2, 1)] {
        let selected = crate::selection::dial_tests::configured_account_status(state);
        let selected_context = ptr::from_ref(&selected).cast_mut().cast();
        assert_eq!(
            unsafe {
                observe(
                    selected_context,
                    port.as_ptr(),
                    account.as_ptr(),
                    1,
                    &mut status,
                )
            },
            0
        );
        assert_eq!((status.state, status.generation), (state, generation));
    }

    let clock = callbacks.media_clock_reader.unwrap();
    let size = size_of::<abi::rptadv_media_clock_reader_v1>() as u32;
    let mut reader = abi::rptadv_media_clock_reader_v1 {
        struct_size: size - 1,
        abi_version: 1,
        clock_kind: 0,
        reserved: 0,
        read_ns: None,
    };
    assert_eq!(unsafe { clock(context, ptr::null_mut()) }, -1);
    assert_eq!(unsafe { clock(context, &mut reader) }, -1);
    reader.struct_size = size;
    reader.abi_version = 0;
    assert_eq!(unsafe { clock(context, &mut reader) }, -1);
    assert!(reader.read_ns.is_none());
    reader.abi_version = 1;
    assert_eq!(unsafe { clock(context, &mut reader) }, 0);
    let read_ns = reader.read_ns.unwrap();
    let start = unsafe { read_ns() };
    assert_ne!(start, 0);
    assert!(unsafe { read_ns() } >= start);
    assert_eq!(reader.clock_kind, 1);
}

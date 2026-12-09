//! Echo metadata is shared; native Asterisk channel operations remain IAX-only.
use super::*;
use rptadv_peer_support::echolink::{abi as echo, host::Provider};
#[path = "../../../peer-support/tests/support/mod.rs"]
pub(crate) mod support;
use crate::bindings as host_abi;
#[path = "../../../peer-support/tests/support/host_accounts.rs"]
pub(crate) mod accounts;
#[path = "../../../peer-support/tests/support/host_media.rs"]
mod media;

#[path = "../../../peer-support/tests/support/peer_metadata.rs"]
mod peer_metadata;

#[test]
fn peer_metadata_writes_only_the_supported_caller_prefix_for_both_protocols() {
    crate::fixture::reset();
    let fixture = support::Fixture::new("network");
    let iax = PeerIo::dial(c"radio@host/200", c"100", 8, || true).unwrap();
    let handles = [
        into_raw(iax, "1000", "2000"),
        Box::into_raw(Box::new(PeerHandle::Echo(fixture.peer()))).cast(),
    ];
    for (index, handle) in handles.into_iter().enumerate() {
        peer_metadata::check(
            std::mem::offset_of!(ffi::rptadv_peer_info_v1, provider_account),
            size_of::<ffi::rptadv_peer_info_v1>(),
            |output| unsafe {
                let output = output.cast::<ffi::rptadv_peer_info_v1>();
                let result = peer_info(ptr::null_mut(), handle, output);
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
                        text(info.remote.data.cast(), info.remote.length),
                        Some(if index == 0 { "2000" } else { "4294967295" })
                    );
                    if info.struct_size as usize == size_of::<ffi::rptadv_peer_info_v1>() {
                        assert!(info.provider_account.data.is_null());
                        assert_eq!(info.provider_account.length, 0);
                    }
                }
                result
            },
        );
        assert_eq!(
            unsafe { peer_info(ptr::null_mut(), handle, ptr::null_mut()) },
            -1
        );
        if index == 0 {
            assert_eq!(unsafe { peer_set_deadline(ptr::null_mut(), handle, 1) }, -1);
        }
        unsafe { peer_destroy(ptr::null_mut(), handle) };
    }
    let mut info: ffi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
    info.struct_size = size_of::<ffi::rptadv_peer_info_v1>() as u32;
    info.abi_version = 1;
    assert_eq!(
        unsafe { peer_info(ptr::null_mut(), ptr::null(), &mut info) },
        -1
    );
    crate::fixture::host(|state| state.clean());
}

#[test]
fn echo_media_and_registration_dispatch_preserves_the_provider_contract() {
    unsafe { media::check(ptr::null_mut()) };
}

pub(crate) fn check_account_retirement(
    host: &ffi::rptadv_host_services_v11,
    set_fault: impl Fn(usize),
    defer_unload: impl FnOnce(),
    retire_during_attach: bool,
) {
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

    struct Withdrawal {
        context: *mut c_void,
        result: AtomicI32,
    }
    unsafe extern "C" fn withdraw(context: *mut c_void) -> i32 {
        // SAFETY: the provider fixture invokes the callback while its synchronous
        // attach call still borrows the live host and probe.
        let probe = unsafe { &*context.cast::<Withdrawal>() };
        let result = unsafe { managed_echo::OPERATIONS.shutdown.unwrap()(probe.context) };
        probe.result.store(result, Ordering::Relaxed);
        0
    }
    unsafe extern "C" fn collect(context: *mut c_void, data: *const c_char, count: usize) {
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), count) };
        unsafe { &mut *context.cast::<Vec<u8>>() }.extend_from_slice(bytes);
    }
    unsafe extern "C" fn current(_: *mut c_void) -> u32 {
        1
    }
    unsafe extern "C" fn step(context: *mut c_void) -> i32 {
        unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
        0
    }

    let local = b"01010101-0101-0101-0101-010101010101";
    let destination = b"EchoLink/4294967295";
    assert_eq!(
        unsafe {
            host.echo_account_status.unwrap()(
                host.context,
                local.as_ptr().cast(),
                local.len(),
                None,
                ptr::null_mut(),
            )
        },
        -1
    );
    let idle = HostServicesOwner::new();
    let mut unconfigured = Vec::<u8>::new();
    assert_eq!(
        unsafe {
            host.echo_account_status.unwrap()(
                idle.descriptor().context,
                local.as_ptr().cast(),
                local.len(),
                Some(collect),
                ptr::from_mut(&mut unconfigured).cast(),
            )
        },
        0
    );
    assert!(unconfigured.is_empty());
    let read_status = |local: &[u8]| {
        let mut report = Vec::<u8>::new();
        let result = unsafe {
            host.echo_account_status.unwrap()(
                host.context,
                local.as_ptr().cast(),
                local.len(),
                Some(collect),
                ptr::from_mut(&mut report).cast(),
            )
        };
        (result, report)
    };
    let published = read_status(local);
    assert_eq!(published.0, 0);
    assert!(
        std::str::from_utf8(&published.1)
            .unwrap()
            .contains(" node=7 generation=4 ")
    );
    assert_eq!(
        read_status(b"09090909-0909-0909-0909-090909090909"),
        (0, Vec::new())
    );
    // The existing provider fixture makes the next account observation fail.
    set_fault(39);
    assert_eq!(read_status(local), (-1, Vec::new()));
    set_fault(0);
    assert_eq!(read_status(local), published);

    let dial = |context| {
        let mut raw = ptr::null_mut();
        let result = unsafe {
            host.peer_dial.unwrap()(
                context,
                destination.as_ptr().cast(),
                destination.len(),
                local.as_ptr().cast(),
                local.len(),
                960,
                Some(current),
                ptr::null_mut(),
                &mut raw,
            )
        };
        // SAFETY: a non-null output transfers one owned host peer to this caller.
        let peer = (!raw.is_null()).then(|| unsafe { Box::from_raw(raw.cast::<PeerHandle>()) });
        (result, peer)
    };
    let (status, unbound) = dial(ptr::null_mut());
    assert_eq!(status, -1);
    assert!(unbound.is_none());
    let (status, peer) = dial(host.context);
    assert_eq!(status, 0);
    let mut owned_peer = peer.unwrap();
    let peer = ptr::from_mut(owned_peer.as_mut()).cast();

    let mut radio = ptr::null_mut();
    assert_eq!(
        unsafe { radio_open(host.context, c"usb".as_ptr(), 3, 8, &mut radio) },
        0
    );
    // SAFETY: the fixture opened one unique Asterisk reservation, retained until
    // the pre- and post-retirement checks both finish.
    let mut radio = unsafe { Box::from_raw(radio.cast::<ReservedRadio>()) };
    let raw_radio = ptr::from_mut(radio.as_mut()).cast();
    let mut info: ffi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
    info.struct_size = size_of_val(&info) as u32;
    info.abi_version = 1;
    assert_eq!(unsafe { peer_info(host.context, peer, &mut info) }, 0);
    assert_eq!(info.account_generation, 4);
    assert_eq!(unsafe { peer_bind_radio(host.context, peer, raw_radio) }, 0);

    if retire_during_attach {
        let probe = Withdrawal {
            context: host.context,
            result: AtomicI32::new(-1),
        };
        let mut registration = ptr::dangling_mut();
        assert_eq!(
            unsafe {
                peer_step_attach(
                    host.context,
                    peer,
                    Some(withdraw),
                    ptr::from_ref(&probe).cast_mut().cast(),
                    &mut registration,
                )
            },
            -1
        );
        assert!(registration.is_null());
        assert_eq!(probe.result.load(Ordering::Relaxed), 1);
    } else {
        // A refused unload retains the application, but fences each stale peer.
        defer_unload();
    }
    assert_eq!(unsafe { peer_info(host.context, peer, &mut info) }, -1);
    assert_eq!(
        unsafe { peer_bind_radio(host.context, peer, raw_radio) },
        -1
    );
    let mut steps = AtomicUsize::new(0);
    let mut registration = ptr::dangling_mut();
    let status = unsafe {
        peer_step_attach(
            host.context,
            peer,
            Some(step),
            ptr::from_mut(&mut steps).cast(),
            &mut registration,
        )
    };
    assert_eq!(status, -1);
    assert!(registration.is_null());
    assert_eq!(steps.load(Ordering::Relaxed), 0);
    let (status, dialled) = dial(host.context);
    assert_eq!(status, -1);
    assert!(dialled.is_none());
}

#[test]
fn echo_binding_rejects_a_quiesced_radio_reservation() {
    crate::fixture::reset();
    let fixture = support::Fixture::new("network");
    unsafe extern "C" fn refuse(_: *const ffi::rptadv_incoming_peer_v1, _: *mut c_void) -> i32 {
        1
    }
    let echo = fixture.peer();
    let owners = Arc::strong_count(&echo);
    // SAFETY: this claimed fixture peer supplies its source and the callback consumes nothing.
    unsafe { incoming_echo(refuse, Arc::clone(&echo)) };
    assert_eq!(Arc::strong_count(&echo), owners);
    let peer = Box::into_raw(Box::new(PeerHandle::Echo(echo))).cast();
    let mut live = ptr::null_mut();
    assert_eq!(
        unsafe { radio_open(ptr::null_mut(), c"usb".as_ptr(), 3, 8, &mut live) },
        0
    );
    assert_eq!(unsafe { peer_bind_radio(ptr::null_mut(), peer, live) }, 0);
    assert_eq!(
        unsafe { radio_metadata_bind(ptr::null_mut(), live, None) },
        0
    );
    assert_eq!(crate::fixture::host(|state| state.channels), 1);
    unsafe { radio_destroy(ptr::null_mut(), live) };
    let mut reservation = ReservedRadio {
        binding: None,
        metadata: None,
        radio: None,
        name: CString::new("quiesced fixture").unwrap(),
    };
    assert_eq!(
        unsafe {
            peer_bind_radio(
                ptr::null_mut(),
                peer,
                ptr::from_mut(&mut reservation).cast(),
            )
        },
        -1
    );
    unsafe { peer_destroy(ptr::null_mut(), peer) };
    crate::fixture::host(|state| state.clean());
}

#[test]
fn echo_handles_never_enter_asterisk_channel_callbacks() {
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
    let mut info: ffi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
    info.struct_size = size_of::<ffi::rptadv_peer_info_v1>() as u32;
    info.abi_version = 1;
    unsafe {
        assert_eq!(peer_info(ptr::null_mut(), handle, &mut info), 0);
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
            text(info.remote.data.cast(), info.remote.length),
            Some("4294967295")
        );
        assert_eq!(
            text(info.local.data.cast(), info.local.length),
            Some("524950")
        );
        assert_eq!(
            text(info.callsign.data.cast(), info.callsign.length),
            Some("W1XYZ-R")
        );
        assert_eq!(peer_rate(ptr::null_mut(), handle), 8000);
        assert_eq!(peer_ready(ptr::null_mut(), handle), -1);
        assert_eq!(peer_send_digit(ptr::null_mut(), handle, b'5'), -1);
        assert_eq!(
            peer_read(ptr::null_mut(), handle, None, ptr::null_mut()),
            -1
        );
        assert_eq!(peer_write(ptr::null_mut(), handle, [0.1].as_ptr(), 1), -1);
        peer_destroy(ptr::null_mut(), handle);
    }
}

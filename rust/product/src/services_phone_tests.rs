//! Sized metadata admits phones only with a complete explicit private-call contract.
use super::*;

unsafe extern "C" fn info(
    mode: *mut c_void,
    peer: *const c_void,
    output: *mut abi::rptadv_peer_info_v1,
) -> i32 {
    unsafe { crate::fixture::peer_info(mode, peer, output) };
    let output = unsafe { &mut *output };
    let bytes = |value: &'static [u8]| abi::rptadv_peer_bytes_v1 {
        data: value.as_ptr(),
        length: value.len(),
    };
    output.protocol = 3;
    output.capabilities = 32;
    output.account_generation = 7;
    output.qso_generation = 9;
    output.remote = bytes(b"aabbccddeeff00112233445566778899");
    output.provider_account = bytes(b"provider");
    match mode.addr() {
        0 => (),
        1 => {
            output.protocol = 1;
            output.capabilities = 12;
            output.remote = bytes(b"2000");
            output.struct_size =
                std::mem::offset_of!(abi::rptadv_peer_info_v1, provider_account) as u32;
            // An ordinary prefix record has no readable account tail.
            output.provider_account = abi::rptadv_peer_bytes_v1 {
                data: ptr::without_provenance(1),
                length: usize::MAX,
            };
        }
        2 => {
            output.struct_size =
                std::mem::offset_of!(abi::rptadv_peer_info_v1, provider_account) as u32
        }
        3 => output.struct_size -= 1,
        4 => output.capabilities = 0,
        5 => output.capabilities = 40,
        6 => output.account_generation = 0,
        7 => output.qso_generation = 0,
        8 => output.provider_account.length = 0,
        9 => output.provider_account.length = 65,
        10 => output.provider_account.data = ptr::null(),
        11 => output.provider_account = bytes(&[0xff]),
        12 => output.provider_account = bytes(b"provider/other"),
        13 => output.remote = bytes(b"AABBCCDDEEFF00112233445566778899"),
        14 => output.capabilities = 64,
        _ => unreachable!(),
    }
    0
}

#[test]
fn phone_requires_a_complete_tail_while_node_peers_keep_the_original_prefix() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for mode in 0..=14 {
        let services = host_services(|table| {
            table.context = ptr::without_provenance_mut(mode);
            table.peer_info = Some(info);
        });
        let handle = crate::fixture::peer();
        let observed = unsafe { services.inspect_peer(handle) };
        assert_eq!(observed.is_ok(), mode <= 1, "borrowed mode {mode}");
        let adopted = unsafe { services.peer(handle) };
        if let Ok(peer) = adopted {
            assert!(mode <= 1);
            if mode == 0 {
                assert!(peer.identity().node().is_none());
                assert_eq!(peer.phone_account().unwrap().as_str(), "provider");
            } else {
                assert_eq!(peer.identity().node(), Some("2000"));
                assert!(peer.phone_account().is_none());
            }
        } else {
            assert!(mode > 1);
            unsafe { crate::fixture::release_peer(handle) };
        }
    }
    let services = host_services(|_| {});
    assert!(unsafe { services.inspect_peer(ptr::null()) }.is_err());
}

#[test]
fn phone_local_binding_uses_node_id_semantics_without_relaxing_asl_wire_ids() {
    static LONG: [u8; 63] = [b'a'; 63];
    static TOO_LONG: [u8; 64] = [b'a'; 64];
    unsafe extern "C" fn local_info(
        mode: *mut c_void,
        peer: *const c_void,
        output: *mut abi::rptadv_peer_info_v1,
    ) -> i32 {
        unsafe { info(ptr::null_mut(), peer, output) };
        let output = unsafe { &mut *output };
        let local: &[u8] = match mode.addr() {
            0 | 4 => b"local-repeater",
            1 => &LONG,
            2 => &TOO_LONG,
            3 => b"bad name",
            5 => "répéteur".as_bytes(),
            6 => b"",
            7 => b"bad[node]",
            _ => unreachable!(),
        };
        output.local = abi::rptadv_peer_bytes_v1 {
            data: local.as_ptr(),
            length: local.len(),
        };
        if mode.addr() == 4 {
            output.protocol = 1;
            output.capabilities = 12;
            output.remote = abi::rptadv_peer_bytes_v1 {
                data: b"2000".as_ptr(),
                length: 4,
            };
        }
        0
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for (mode, expected) in [true, true, false, false, false, true, false, false]
        .into_iter()
        .enumerate()
    {
        let services = host_services(|table| {
            table.context = ptr::without_provenance_mut(mode);
            table.peer_info = Some(local_info);
        });
        let handle = crate::fixture::peer();
        let observed = unsafe { services.inspect_peer(handle) };
        unsafe { crate::fixture::release_peer(handle) };
        assert_eq!(
            observed.is_ok(),
            expected,
            "phone local binding mode {mode}"
        );
    }
}

#[test]
fn optional_phone_group_requires_the_complete_host11_table() {
    let mut table = unsafe { *crate::fixture::host_descriptor() };
    let phone = offset_of!(abi::rptadv_host_services_v11, phone_provider);
    let radio = offset_of!(abi::rptadv_host_services_v11, station_binding);
    let full = size_of_val(&table);
    assert_eq!((radio, phone, full), (384, 392, 416));
    for truncated in radio..phone + size_of::<*const ()>() {
        table.struct_size = truncated as u32;
        assert!(unsafe { HostServices::open(&table) }.is_err());
    }
    table.struct_size = full as u32;
    table.phone_provider = ptr::null();
    let services = unsafe { HostServices::open(&table) }.unwrap();
    assert!(services.phone_provider().is_err());

    let mut group: abi::rptadv_phone_provider_v2 = unsafe { std::mem::zeroed() };
    group.struct_size = std::mem::size_of_val(&group) as u32;
    group.abi_version = 2;
    table.phone_provider = &group;
    let services = unsafe { HostServices::open(&table) }.unwrap();
    assert!(
        services.phone_provider().is_err(),
        "an empty group cannot stage a phone account"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn private_phone_requires_its_account_callbacks_and_qualified_host_source() {
    use crate::link::session::tests::{fixture_phone_provider, peer_table};
    use rptadv_private_phone_host::abi::rptadv_phone_provider_v2 as Provider;

    let valid = *fixture_phone_provider();
    let services = |group, source| {
        let group: &'static Provider = Box::leak(Box::new(group));
        let mut table = peer_table(true, true, source);
        table.phone_provider = ptr::from_ref(group).cast();
        // SAFETY: the immutable host and nested group outlive all copied capabilities.
        unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap()
    };
    assert!(services(valid, true).phone_provider().is_ok());
    assert!(services(valid, false).phone_provider().is_err());
    let incomplete: [fn(&mut Provider); 12] = [
        |table| table.abi_version = 1,
        |table| table.struct_size -= 1,
        |table| table.prepare = None,
        |table| table.apply = None,
        |table| table.restore = None,
        |table| table.release = None,
        |table| table.observe = None,
        |table| table.begin = None,
        |table| table.poll = None,
        |table| table.cancel = None,
        |table| table.send_prepared_timed = None,
        |table| table.media_clock_reader = None,
    ];
    for remove in incomplete {
        let mut group = valid;
        remove(&mut group);
        assert!(matches!(
            services(group, true).phone_provider(),
            Err(Error::Admission)
        ));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn phone_dial_releases_handles_returned_during_provider_failure() {
    use crate::{
        link::session::tests::{fixture_phone_provider, peer_table},
        phone::accounts::DialAccount,
    };
    use rptadv_private_phone_host::abi as phone_abi;
    use std::cell::Cell;

    struct DialScript {
        fail_begin: Cell<bool>,
        status_with_peer: Cell<Option<i32>>,
        cancelled: Cell<usize>,
    }
    unsafe extern "C" fn begin(
        context: *mut c_void,
        _: *const u8,
        _: *const u8,
        _: u64,
        _: phone_abi::rptadv_peer_bytes_v1,
        _: usize,
        pending: *mut *mut c_void,
    ) -> i32 {
        let script = unsafe { &*context.cast::<DialScript>() };
        unsafe { pending.write(context) };
        if script.fail_begin.get() { -1 } else { 0 }
    }
    unsafe extern "C" fn poll(
        context: *mut c_void,
        _: *mut c_void,
        _: *mut phone_abi::rptadv_phone_progress_v1,
        peer: *mut *mut c_void,
    ) -> i32 {
        let script = unsafe { &*context.cast::<DialScript>() };
        if let Some(status) = script.status_with_peer.get() {
            unsafe { peer.write(crate::fixture::peer()) };
            status
        } else {
            1
        }
    }
    unsafe extern "C" fn cancel(context: *mut c_void, _: *mut c_void) {
        let script = unsafe { &*context.cast::<DialScript>() };
        script.cancelled.set(script.cancelled.get() + 1);
    }

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let script = DialScript {
        fail_begin: Cell::new(true),
        status_with_peer: Cell::new(None),
        cancelled: Cell::new(0),
    };
    let provider = phone_abi::rptadv_phone_provider_v2 {
        begin: Some(begin),
        poll: Some(poll),
        cancel: Some(cancel),
        ..*fixture_phone_provider()
    };
    let mut table = peer_table(true, true, true);
    table.context = ptr::from_ref(&script).cast_mut().cast();
    table.phone_provider = ptr::from_ref(&provider).cast();
    table.peer_destroy = unsafe { (*crate::fixture::host_descriptor()).peer_destroy };
    // The fixture data and its descriptor outlive both dial attempts.
    let services = unsafe { HostServices::open(&table) }.unwrap();
    let account = DialAccount {
        port: crate::fixture::station::LOCAL.parse().unwrap(),
        binding: "3fa7a88f-bffa-495c-928f-283f8f5c158a".parse().unwrap(),
        identity: PhoneAccountId::new("fixture-phone").unwrap(),
        generation: 1,
    };
    assert!(matches!(
        services.begin_phone(&account, "123"),
        Err(Error::Operation)
    ));
    assert_eq!(script.cancelled.get(), 1);

    script.fail_begin.set(false);
    let mut progress = unsafe { std::mem::zeroed::<abi::rptadv_phone_progress_v1>() };
    for status in [-1, 1] {
        let cancelled = script.cancelled.get();
        let mut dial = services.begin_phone(&account, "123").unwrap();
        script.status_with_peer.set(None);
        assert!(matches!(dial.poll(&mut progress), Ok(None)));

        let destroyed = crate::fixture::PEER_DROPS.load(Ordering::Relaxed);
        script.status_with_peer.set(Some(status));
        assert!(matches!(dial.poll(&mut progress), Err(Error::Operation)));
        assert_eq!(
            crate::fixture::PEER_DROPS.load(Ordering::Relaxed),
            destroyed + 1
        );
        assert_eq!(script.cancelled.get(), cancelled);
        drop(dial);
        assert_eq!(script.cancelled.get(), cancelled + 1);
    }
}

#[test]
fn asl_host_extension_rejects_a_partially_present_provider_pointer() {
    let mut table = unsafe { *crate::fixture::host_descriptor() };
    let start = offset_of!(abi::rptadv_host_services_v11, asl_provider);
    let end = start + size_of::<*const ()>();
    assert_eq!((start, end), (400, 408));
    for available in start..=end {
        table.struct_size = available as u32;
        assert!(
            unsafe { HostServices::open(&table) }.is_err(),
            "truncated host table with {available} readable bytes"
        );
    }
    table.struct_size = size_of_val(&table) as u32;
    table.asl_provider = ptr::null();
    assert!(
        unsafe { HostServices::open(&table) }
            .unwrap()
            .asl_provider()
            .is_err()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn managed_link_providers_match_host_playout_and_require_the_asl_participant_prefix() {
    use crate::link::session::tests::peer_table;
    use abi::rptadv_asl_provider_v2 as Provider;

    let services = |group: Provider, stepped, prepared| {
        let provider: &'static Provider = Box::leak(Box::new(group));
        host_services(|table| {
            *table = peer_table(stepped, prepared, false);
            table.asl_provider = provider;
            table.managed_echo_provider = &crate::fixture::echo::PROVIDER;
        })
    };
    let pbx = crate::fixture::asl::PROVIDER;
    let frontend = Provider {
        media_kind: 1,
        ..pbx
    };
    for (stepped, prepared) in [(false, false), (true, false), (true, true)] {
        for (group, accepted) in [(pbx, true), (frontend, prepared)] {
            let host = services(group, stepped, prepared);
            assert_eq!(
                host.asl_provider().is_ok(),
                accepted,
                "ASL media kind {}, stepped={stepped}, prepared={prepared}",
                group.media_kind
            );
            assert_eq!(
                host.echo_provider().is_ok(),
                prepared,
                "EchoLink stepped={stepped}, prepared={prepared}"
            );
        }
    }

    let prefix = offset_of!(Provider, prepare_with_codecs) as u32;
    let host = services(
        Provider {
            struct_size: prefix,
            ..pbx
        },
        false,
        false,
    );
    let accepted = host.asl_provider().unwrap();
    assert_eq!(accepted.media_kind, 2);
    assert!(accepted.originate.is_some());
    assert!(accepted.prepare_with_codecs.is_none() && accepted.peer_codec.is_none());

    type Edit = fn(&mut Provider);
    let incomplete: [(&str, Edit); 8] = [
        ("version", |p| p.abi_version = 1),
        ("short prefix", |p| {
            p.struct_size = offset_of!(Provider, originate) as u32
        }),
        ("media kind", |p| p.media_kind = 0),
        ("reserved", |p| p.reserved = 1),
        ("prepare", |p| p.prepare = None),
        ("step", |p| p.step = None),
        ("observe", |p| p.observe = None),
        ("originate", |p| p.originate = None),
    ];
    for (field, change) in incomplete {
        let mut group = pbx;
        change(&mut group);
        let host = services(group, true, true);
        assert!(
            matches!(host.asl_provider(), Err(Error::Admission)),
            "{field}"
        );
        assert!(
            host.echo_provider().is_ok(),
            "{field} affected the independent EchoLink provider"
        );
    }
}

#[test]
fn managed_echo_pointer_accepts_only_complete_host_extents_and_functions() {
    unsafe extern "C" fn begin(_: *mut c_void, _: u64, _: u64) -> i32 {
        0
    }
    unsafe extern "C" fn row(
        _: *mut c_void,
        _: u64,
        _: *const abi::rptadv_managed_echo_row_v1,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn step(_: *mut c_void, _: u64, _: u32) -> i32 {
        0
    }
    unsafe extern "C" fn shutdown(_: *mut c_void) -> i32 {
        0
    }
    let (peer, _owner) = crate::link::session::tests::peer_with_egress(8000, true, true);
    let mut table = peer.services.0;
    let start = std::mem::offset_of!(abi::rptadv_host_services_v11, managed_echo_provider);
    let end = start + size_of::<*const ()>();
    assert_eq!((start, end), (408, 416));
    unsafe extern "C" fn observe(
        _: *mut c_void,
        _: *const u8,
        _: *const u8,
        _: u64,
        _: *mut abi::rptadv_managed_echo_status_v1,
    ) -> i32 {
        -1
    }
    let complete = || abi::rptadv_managed_echo_provider_v2 {
        struct_size: size_of::<abi::rptadv_managed_echo_provider_v2>() as u32,
        abi_version: 2,
        begin: Some(begin),
        row: Some(row),
        step: Some(step),
        shutdown: Some(shutdown),
        observe: Some(observe),
    };
    let group = complete();
    table.managed_echo_provider = &group;
    for size in start..=end {
        table.struct_size = size as u32;
        let opened = unsafe { HostServices::open(&table) };
        if size == end {
            assert!(opened.unwrap().echo_provider().is_ok());
        } else {
            assert!(opened.is_err(), "partial Echo pointer at extent {size}");
        }
    }
    table.managed_echo_provider = ptr::null();
    assert!(
        unsafe { HostServices::open(&table) }
            .unwrap()
            .echo_provider()
            .is_err()
    );
    for missing in 0..7 {
        let mut group = complete();
        match missing {
            0 => group.begin = None,
            1 => group.row = None,
            2 => group.step = None,
            3 => group.shutdown = None,
            4 => group.struct_size -= 1,
            5 => group.observe = None,
            _ => group.abi_version = 1,
        }
        table.managed_echo_provider = &group;
        assert!(
            unsafe { HostServices::open(&table) }
                .unwrap()
                .echo_provider()
                .is_err(),
            "incomplete Echo group variant {missing}"
        );
    }
}

#[test]
fn managed_providers_reject_misaligned_abi_headers() {
    const EXTENT: usize = size_of::<abi::rptadv_managed_echo_provider_v2>()
        + size_of::<abi::rptadv_asl_provider_v2>()
        + size_of::<abi::rptadv_phone_provider_v2>();
    #[repr(align(8))]
    struct Table([u8; EXTENT + 1]);

    let mut table = Table([0; EXTENT + 1]);
    table.0[1..5].copy_from_slice(&(EXTENT as u32).to_ne_bytes());
    table.0[5..9].copy_from_slice(&2u32.to_ne_bytes());
    let unaligned = table.0[1..].as_ptr();
    let mut host = unsafe { *crate::fixture::host_descriptor() };
    host.managed_echo_provider = unaligned.cast();
    host.asl_provider = unaligned.cast();
    host.phone_provider = unaligned.cast();
    // The fixed header is readable, but its address cannot admit a provider table.
    let opened = unsafe { HostServices::open(&host) }.unwrap();
    assert!(matches!(opened.echo_provider(), Err(Error::Admission)));
    assert!(matches!(opened.asl_provider(), Err(Error::Admission)));
    assert!(matches!(opened.phone_provider(), Err(Error::Admission)));
}

#[cfg(target_os = "linux")]
#[path = "services_phone_source_tests.rs"]
mod source;

#[cfg(target_os = "linux")]
#[test]
fn asl_peer_preparation_retains_the_optional_negotiated_codec() {
    use crate::{fixture, link::session::PeerSession};
    use rpt_advanced_core::audio::LinkAudioQueue;

    type ReadCodec = unsafe extern "C" fn(*const c_void, *mut u8, usize) -> usize;
    unsafe extern "C" fn unavailable(_: *const c_void, _: *mut u8, _: usize) -> usize {
        0
    }
    unsafe extern "C" fn negotiated(_: *const c_void, output: *mut u8, capacity: usize) -> usize {
        let codec = b"ulaw";
        if capacity < codec.len() {
            return 0;
        }
        // SAFETY: the caller provides a writable output span covering capacity bytes.
        unsafe { ptr::copy_nonoverlapping(codec.as_ptr(), output, codec.len()) };
        codec.len()
    }

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let cases: [(Option<ReadCodec>, Option<&str>); 3] = [
        (None, None),
        (Some(unavailable), None),
        (Some(negotiated), Some("ulaw")),
    ];
    for (read, expected) in cases {
        let provider = abi::rptadv_asl_provider_v2 {
            peer_codec: read,
            peer_radio_ingress: None,
            ..fixture::asl::PROVIDER
        };
        // SAFETY: this process-lifetime fixture exposes the complete host table.
        let mut table = unsafe { *fixture::host_descriptor() };
        table.asl_provider = &provider;
        // SAFETY: the prepared peer drops before its admitted provider table.
        let services = unsafe { HostServices::open(&table) }.unwrap();
        // SAFETY: the fixture transfers one new live native peer to this host.
        let io = unsafe { services.peer(fixture::peer()) }.unwrap();
        let (_, output) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
        let (_session, control) = PeerSession::prepare(io, output, "1000", "2000", true).unwrap();
        assert_eq!(control.codec.as_deref(), expected);
    }
}

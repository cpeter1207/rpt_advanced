//! Validate registration observations at the same provider boundary used by status.
use super::*;
use crate::host::status::Account;
use rpt_advanced_core::config::resources::candidate::ResourceId;
use rptadv_private_phone_host::abi::{rptadv_phone_account_status_v1, rptadv_phone_provider_v2};

unsafe extern "C" fn phone_status(
    context: *mut c_void,
    _: *const u8,
    _: *const u8,
    generation: u64,
    output: *mut rptadv_phone_account_status_v1,
) -> i32 {
    let mode = context.addr() as u32;
    let mut value = rptadv_phone_account_status_v1 {
        struct_size: size_of::<rptadv_phone_account_status_v1>() as u32,
        abi_version: 1,
        generation: if mode == 0 { 0 } else { generation },
        state: if mode >= 6 { 2 } else { mode },
        reserved: 0,
    };
    match mode {
        6 => value.generation += 1,
        7 => value.struct_size -= 1,
        8 => value.abi_version = 0,
        9 => value.reserved = 1,
        _ => (),
    }
    // SAFETY: the observer supplies one writable status record with the published extent.
    unsafe { output.write(value) };
    if mode == 10 { -1 } else { 0 }
}

unsafe extern "C" fn echo_status(
    context: *mut c_void,
    _: *const u8,
    _: *const u8,
    label: u64,
    output: *mut abi::rptadv_managed_echo_status_v1,
) -> i32 {
    let mode = context.addr() as u32;
    let mut value = abi::rptadv_managed_echo_status_v1 {
        struct_size: size_of::<abi::rptadv_managed_echo_status_v1>() as u32,
        abi_version: 1,
        generation: label,
        state: mode.min(4),
        registered: u32::from(mode == 2),
        fresh: u32::from(mode == 2),
        available: u32::from(mode != 3),
    };
    match mode {
        5 => value.generation = 0,
        6 => value.struct_size -= 1,
        7 => value.abi_version = 0,
        8 => value.registered = 2,
        9 => value.fresh = 2,
        10 => value.available = 2,
        11 => return -1,
        _ => (),
    }
    // SAFETY: the observer supplies one writable status record with the published extent.
    unsafe { output.write(value) };
    0
}

unsafe extern "C" fn asl_status(
    context: *mut c_void,
    identity: *const abi::rptadv_asl_identity_v1,
    output: *mut u32,
) -> i32 {
    // SAFETY: Account::observe provides a complete identity and scalar output.
    let identity = unsafe { &*identity };
    if (identity.wire, identity.udp_port, identity.generation) != (716701, 4569, 7) {
        return -1;
    }
    unsafe { output.write(context.addr() as u32) };
    0
}

#[test]
fn registration_reports_keep_only_valid_current_provider_states() {
    // The only replacement callbacks write fixture observations. The other native
    // operations and their retained signatures are the existing private peer fixture.
    let phone: &'static rptadv_phone_provider_v2 = Box::leak(Box::new(rptadv_phone_provider_v2 {
        observe: Some(phone_status),
        ..private_phone_fixture::PROVIDER
    }));
    let echo: &'static abi::rptadv_managed_echo_provider_v2 =
        Box::leak(Box::new(abi::rptadv_managed_echo_provider_v2 {
            observe: Some(echo_status),
            ..crate::fixture::echo::PROVIDER
        }));
    let asl: &'static abi::rptadv_asl_provider_v2 =
        Box::leak(Box::new(abi::rptadv_asl_provider_v2 {
            observe: Some(asl_status),
            ..crate::fixture::asl::PROVIDER
        }));
    let services = |mode| {
        let mut table = peer_table(true, true, true);
        table.context = ptr::without_provenance_mut(mode);
        table.phone_provider = ptr::from_ref(phone).cast();
        table.managed_echo_provider = echo;
        table.asl_provider = asl;
        // SAFETY: the leaked records retain the immutable fixture callbacks for the test process.
        unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap()
    };
    let port: ResourceId = "00000000-0000-4000-8000-000000000007".parse().unwrap();
    let binding: ResourceId = "00000000-0000-4000-8000-000000000008".parse().unwrap();
    let phone = Account::Phone { generation: 7 };
    for (mode, expected) in ["inactive", "starting", "registered", "retiring", "failed"]
        .into_iter()
        .enumerate()
    {
        let status = phone.observe(services(mode), port, binding).unwrap();
        assert_eq!(status.state, expected);
        assert_eq!(status.registered, mode == 2);
        assert_eq!(status.generation, if mode == 0 { 0 } else { 7 });
    }
    for mode in 5..=10 {
        assert!(phone.observe(services(mode), port, binding).is_none());
    }
    let echo = Account::Echo { label: 11 };
    for (mode, expected) in [(1, "registering"), (2, "online"), (3, "retrying")] {
        let status = echo.observe(services(mode), port, binding).unwrap();
        assert_eq!(status.state, expected);
        assert_eq!(status.generation, 11);
        assert_eq!(status.registered, mode == 2);
        assert_eq!(status.fresh, Some(mode == 2));
        assert_eq!(status.available, Some(mode != 3));
    }
    for mode in [0, 4, 5, 6, 7, 8, 9, 10, 11] {
        assert!(echo.observe(services(mode), port, binding).is_none());
    }
    let asl = Account::Asl {
        generation: 7,
        wire: 716701,
        udp_port: 4569,
    };
    for (mode, expected) in [
        "disabled",
        "dormant",
        "pending",
        "registered",
        "retry",
        "withdrawn",
    ]
    .into_iter()
    .enumerate()
    {
        let status = asl.observe(services(mode), port, binding).unwrap();
        assert_eq!(
            (status.state, status.registered, status.generation),
            (expected, mode == 3, 7)
        );
    }
    assert!(asl.observe(services(6), port, binding).is_none());
    let stale = Account::Asl {
        generation: 8,
        wire: 716701,
        udp_port: 4569,
    };
    assert!(stale.observe(services(3), port, binding).is_none());

    let mut missing = peer_table(true, true, true);
    missing.phone_provider = ptr::null();
    missing.managed_echo_provider = ptr::null();
    missing.asl_provider = ptr::null();
    let missing = unsafe { HostServices::open(Box::leak(Box::new(missing))) }.unwrap();
    for account in [phone, echo, asl] {
        assert!(account.observe(missing, port, binding).is_none());
    }
}

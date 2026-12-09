use super::*;

#[test]
fn station_visitor_keeps_previous_policy_when_a_required_record_is_incomplete() {
    // SAFETY: these C records contain integers, floats and nullable pointers.
    let (mut station, mut radio): (
        abi::UrpNativeStationConfig,
        abi::rptadv_radio_session_config,
    ) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    let mut policy: Option<(u32, u32)> = None;
    let mut visit = |station| {
        // SAFETY: the callback is synchronous and all supplied records outlive the call.
        let status = unsafe { inspect(ptr::from_mut(&mut policy).cast(), station) };
        (status, policy)
    };

    station.struct_size = size_of::<abi::UrpNativeStationConfig>() as u32;
    station.abi_version = abi::URP_NATIVE_CONFIG_ABI_VERSION;
    radio.struct_size = size_of::<abi::rptadv_radio_session_config>() as u32;
    radio.abi_version = 5;
    radio.receive.vad_mode = 2;
    station.radio = ptr::from_ref(&radio).cast();
    assert_eq!(visit(&station), (0, Some((2, 7_680))));

    let previous = (-1, Some((2, 7_680)));
    assert_eq!(visit(ptr::null()), previous);
    let mut incompatible = station;
    incompatible.struct_size = size_of::<u32>() as u32;
    assert_eq!(visit(&incompatible), previous);
    incompatible = station;
    incompatible.abi_version += 1;
    assert_eq!(visit(&incompatible), previous);
    incompatible = station;
    incompatible.radio = ptr::null();
    assert_eq!(visit(&incompatible), previous);

    let mut incompatible_radio = radio;
    incompatible_radio.struct_size = size_of::<u32>() as u32;
    incompatible.radio = ptr::from_ref(&incompatible_radio).cast();
    assert_eq!(visit(&incompatible), previous);
    incompatible_radio = radio;
    incompatible_radio.abi_version += 1;
    incompatible.radio = ptr::from_ref(&incompatible_radio).cast();
    assert_eq!(visit(&incompatible), previous);

    radio.receive.vad_mode = 0;
    station.radio = ptr::from_ref(&radio).cast();
    assert_eq!(visit(&station), (0, Some((0, 0))));
}

#[test]
fn station_plan_only_copies_complete_provider_operation_tables() {
    // SAFETY: the native operation table consists of sizes, nullable pointers and callbacks.
    let mut table: abi::UrpStationOwnershipDescriptor = unsafe { std::mem::zeroed() };
    let table_size = size_of::<abi::UrpStationOwnershipDescriptor>() as u32;
    table.struct_size = table_size;
    // SAFETY: the fixture owns a complete, initialized and aligned table.
    let copied = unsafe { complete(&table) }.expect("complete ownership table");
    assert_eq!(copied.struct_size, table_size);

    table.struct_size = size_of::<u32>() as u32;
    // SAFETY: the rejected table still has a readable size prefix.
    assert!(matches!(unsafe { complete(&table) }, Err(-2)));
    let unaligned = ptr::from_ref(&table).wrapping_byte_add(1);
    // SAFETY: this byte address stays in the allocation and is rejected before a read.
    assert!(matches!(unsafe { complete(unaligned) }, Err(-2)));
    // SAFETY: a null pointer is rejected without dereferencing it.
    assert!(matches!(
        unsafe { complete::<abi::UrpStationOwnershipDescriptor>(ptr::null()) },
        Err(-2)
    ));
}

#[test]
fn station_plan_checks_both_released_provider_extension_tables() {
    type TableCase<T> = (&'static str, fn(&mut T));

    // SAFETY: the released product DSO supplies the documented immutable tables.
    let product = unsafe { libloading::Library::new("libusbradioplus_product.so.1") }.unwrap();
    // SAFETY: these exact typed getters and all their pointers outlive the checks.
    let (ownership, physical) = unsafe {
        let ownership = product
            .get::<unsafe extern "C" fn() -> *const abi::UrpStationOwnershipDescriptor>(
                b"usbradioplus_station_ownership_descriptor\0",
            )
            .unwrap()();
        let physical = product
            .get::<unsafe extern "C" fn() -> *const abi::UrpPreparationDescriptor>(
                b"usbradioplus_physical_preparation_descriptor\0",
            )
            .unwrap()();
        checked_station_tables(ownership, physical).unwrap()
    };

    let ownership_cases: [TableCase<abi::UrpStationOwnershipDescriptor>; 3] = [
        ("ABI", |table| table.abi_version += 1),
        ("missing capability", |table| {
            table.capability_name = ptr::null()
        }),
        ("wrong capability", |table| {
            table.capability_name = c"usbradioplus.preparation1".as_ptr();
        }),
    ];
    for (case, change) in ownership_cases {
        let mut invalid = ownership;
        change(&mut invalid);
        // SAFETY: both tables are fully allocated and any non-null name is static.
        assert_eq!(
            unsafe { checked_station_tables(&invalid, &physical) }.err(),
            Some(-2),
            "ownership {case}"
        );
    }

    let physical_cases: [TableCase<abi::UrpPreparationDescriptor>; 8] = [
        ("ABI", |table| table.abi_version += 1),
        ("missing capability", |table| {
            table.capability_name = ptr::null()
        }),
        ("wrong capability", |table| {
            table.capability_name = c"usbradioplus.preparation1".as_ptr();
        }),
        ("prepare", |table| table.prepare = None),
        ("equal", |table| table.equal = None),
        ("create", |table| table.create = None),
        ("prepare_update", |table| table.prepare_update = None),
        ("link_prepare", |table| table.link_prepare = None),
    ];
    for (case, change) in physical_cases {
        let mut invalid = physical;
        change(&mut invalid);
        // SAFETY: both tables are fully allocated and any non-null name is static.
        assert_eq!(
            unsafe { checked_station_tables(&ownership, &invalid) }.err(),
            Some(-2),
            "physical {case}"
        );
    }
}

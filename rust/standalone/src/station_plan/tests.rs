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
    // SAFETY: a null pointer is rejected without dereferencing it.
    assert!(matches!(
        unsafe { complete::<abi::UrpStationOwnershipDescriptor>(ptr::null()) },
        Err(-2)
    ));
}

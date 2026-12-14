//! Control-side contracts for the simulated radio attached to a Network Hub.

use super::*;
use crate::{
    configuration_radio::{PreparationError, PreparedStation, RadioPreparationApi},
    network_hub::FRAME_SAMPLES,
};
use rpt_advanced_core::{
    config::resources::candidate::ResourceKind, remote_base_command::RemoteCommand,
};
use serde_json::{Value, json};
use std::num::NonZeroU64;

fn prepare(api: &RadioPreparationApi, audio: Value) -> PreparedStation {
    let local = test_station::LOCAL;
    let configuration = test_station::prepare(
        &[(local, "1000", json!({}))],
        &[(local, ResourceKind::Interface, "", json!({"audio":audio}))],
    );
    let profile = configuration
        .runtime()
        .radio
        .port(local.parse().unwrap())
        .unwrap();
    api.prepare_station(profile, "6").unwrap()
}

fn plan() -> StationBinding {
    let api = RadioPreparationApi::open().unwrap();
    let station = prepare(&api, json!({"backend":"network_hub"}));
    let services = host_services(|table| table.station_binding = ptr::null());
    services
        .prepare_station_binding(&station, NonZeroU64::MIN)
        .unwrap()
}

#[test]
fn network_hub_distinguishes_a_physical_station_with_the_same_controller_policy() {
    let api = RadioPreparationApi::open().unwrap();
    let hub = prepare(&api, json!({"backend":"network_hub"}));
    let physical = || prepare(&api, json!({"device_identifier":"usb"}));
    let radio = physical();
    assert_eq!(hub.controller_policy(), radio.controller_policy());
    assert!(!hub.equivalent(&radio).unwrap());
    assert!(!radio.equivalent(&hub).unwrap());
    assert!(radio.equivalent(&physical()).unwrap());
    assert!(radio.prepare_peer(8_000, 160).is_ok());
    assert!(matches!(
        hub.prepare_peer(8_000, 160),
        Err(PreparationError::Unsupported("network_hub"))
    ));
}

#[test]
fn network_hub_station_reuses_its_clock_and_requires_a_complete_frame() {
    let hub = plan();
    assert!(matches!(
        hub.open_radio(FRAME_SAMPLES - 1),
        Err(Error::Admission)
    ));
    let mut radio = hub.open_radio(FRAME_SAMPLES).unwrap();
    assert_eq!(radio.maximum_frames(), FRAME_SAMPLES);
    assert_eq!(radio.poll_quiesce(), Ok(true));
    assert_eq!(radio.stage_station_binding(&hub), Ok(StationStage::Staged));
    for commit in [false, true] {
        assert_eq!(
            radio.finish_station_binding(commit),
            Ok(StationFinish::Complete)
        );
    }

    unsafe extern "C" fn receive(
        _: *mut c_void,
        _: *const abi::UrpNativeReceiveMetadata,
        _: *mut f32,
        _: u32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn transmit(
        _: *mut c_void,
        _: *mut f32,
        _: u32,
        _: *mut u32,
        _: *mut u32,
    ) -> i32 {
        0
    }
    let activate = |radio: &mut Radio, receiver, transmitter| {
        // SAFETY: the static no-op callbacks do not use a context and outlive the radio.
        unsafe { radio.activate(receiver, ptr::null_mut(), transmitter, ptr::null_mut()) }
    };
    assert_eq!(
        activate(&mut radio, None, Some(transmit)),
        Err(Error::Admission)
    );
    assert_eq!(
        activate(&mut radio, Some(receive), None),
        Err(Error::Admission)
    );
    assert_eq!(activate(&mut radio, Some(receive), Some(transmit)), Ok(()));
    assert_eq!(
        activate(&mut radio, Some(receive), Some(transmit)),
        Err(Error::Operation)
    );
}

#[test]
fn network_hub_ignores_signal_output_and_declines_hardware_operations() {
    let mut radio = plan().open_radio(FRAME_SAMPLES).unwrap();
    assert_eq!(
        radio.receive_policy(),
        Ok(ReceivePolicy {
            mode: 0,
            preroll_frames: 0
        })
    );
    assert!(radio.physical_status_raw().is_none());

    // SAFETY: the ABI records hold only integers and nullable pointers. Fill in
    // the version and size used by their existing callers before dispatch.
    let (mut control, mut binding, mut publish): (
        abi::rptadv_radio_control_v1,
        abi::UrpAstSiteBinding,
        abi::UrpAstSiteRequest,
    ) = unsafe { std::mem::zeroed() };
    control.struct_size = size_of_val(&control) as u32;
    control.abi_version = 1;
    control.command.struct_size = size_of_val(&control.command) as u32;
    control.command.abi_version = 1;
    control.keyed = 1;
    control.forced_ctcss_tenths_hz = 1_000;
    for (operation, command, expected) in [
        (3, 0, Ok(String::new())),
        (4, 0, Ok(String::new())),
        (2, abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT, Ok(String::new())),
        (
            2,
            abi::URP_AST_COMMAND_SET_SUBAUDIBLE_OVERRIDE,
            Ok(String::new()),
        ),
        (2, abi::URP_AST_COMMAND_READ_EEPROM, Err(-7)),
        (7, 0, Err(-7)),
    ] {
        control.operation = operation;
        control.command.command = command;
        assert_eq!(radio.maintenance(&mut control), expected);
    }

    binding.struct_size = size_of_val(&binding) as u32;
    binding.abi_version = 1;
    publish.struct_size = size_of_val(&publish) as u32;
    publish.abi_version = 1;
    assert_eq!(radio.site_bind(0, &binding), Err(-7));
    assert_eq!(radio.site_publish(0, &publish), Err(-7));
    assert!(matches!(radio.site_snapshot(0), Err(-7)));
    let request = RemoteCommand::Status { long: false }.wire();
    assert!(matches!(
        radio.remote_submit(&request, true, false),
        Err(-7)
    ));
}

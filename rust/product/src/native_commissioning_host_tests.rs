//! Native commissioning actions against the deterministic station driver.

use super::*;
use crate::{
    fixture::{self, station},
    host::tests::{clock, media},
    services::HostServices,
};
use rpt_advanced_core::config::resources::candidate::ResourceKind;
use std::sync::{Mutex, atomic::AtomicPtr};

#[derive(Clone, Copy, Default)]
struct Meters {
    carrier: bool,
    qualified: bool,
    input_peak: f32,
    output_peak: f32,
    transmit_peak: f32,
    clipped: bool,
}

#[derive(Default)]
struct Driver {
    staged: AtomicU32,
    keyed_stages: AtomicU32,
    callbacks: AtomicPtr<Callbacks>,
    hold_quiescence: AtomicBool,
    meters: Mutex<Option<Meters>>,
}

unsafe extern "C" fn stage(context: *mut c_void, _: *mut c_void, _: *const c_void) -> i32 {
    // SAFETY: the fixture keeps its driver alive through every native station operation.
    let driver = unsafe { &*context.cast::<Driver>() };
    driver.staged.fetch_add(1, Ordering::AcqRel);
    // SAFETY: a test publishing this pointer retains the callback owner throughout staging.
    if let Some(callbacks) = unsafe { driver.callbacks.load(Ordering::Acquire).as_ref() }
        && callbacks.drive.active(callbacks.now()) == Some(TestDrive::CtcssReference)
    {
        driver.keyed_stages.fetch_add(1, Ordering::AcqRel);
    }
    0
}

unsafe extern "C" fn finish(_: *mut c_void, _: *mut c_void, phase: u32) -> i32 {
    if matches!(phase, 1 | 2) { 0 } else { -1 }
}

unsafe extern "C" fn quiesce(context: *mut c_void, _: *mut c_void) -> i32 {
    // SAFETY: the fixture keeps its driver alive until the native owner retires.
    i32::from(
        unsafe { &*context.cast::<Driver>() }
            .hold_quiescence
            .load(Ordering::Acquire),
    )
}

unsafe extern "C" fn control(
    context: *mut c_void,
    radio: *mut c_void,
    request: *mut abi::rptadv_radio_control_v1,
    sink: abi::rptadv_text_sink_v1,
    sink_context: *mut c_void,
) -> i32 {
    // SAFETY: the native call lends the complete request prefix through this callback.
    if unsafe { (*request).operation } != abi::RPTADV_RADIO_CONTROL_PHYSICAL_STATUS {
        return unsafe {
            ((*fixture::host_descriptor()).radio_control.unwrap())(
                context,
                radio,
                request,
                sink,
                sink_context,
            )
        };
    }
    // SAFETY: the fixture's driver remains live and this operation lends the full status report.
    let driver = unsafe { &*context.cast::<Driver>() };
    let Some(meters) = *driver.meters.lock().unwrap() else {
        return -7;
    };
    let report = unsafe { &mut *request.cast::<abi::rptadv_radio_physical_status_v1>() };
    report.accepted_abi_version = 1;
    report.status.running = 1;
    report.status.carrier_active = u32::from(meters.carrier);
    report.status.receiver_keyed = u32::from(meters.qualified);
    report.status.receive_input_peak = meters.input_peak;
    report.status.receive_output_peak = meters.output_peak;
    report.status.transmit_output_peak = meters.transmit_peak;
    report.status.receive_input_rail_samples = meters.clipped.into();
    0
}

fn begin(driver: &Driver) -> (Host, ResourceId, RadioPortProfile) {
    // SAFETY: the fixture's static descriptor is initialized and the driver outlives the host.
    let mut services = unsafe { fixture::host_descriptor().read() };
    let mut binding = station::BINDING.0;
    binding.stage_update = Some(stage);
    services.station_binding = Box::leak(Box::new(binding));
    services.context = ptr::from_ref(driver).cast_mut().cast();
    services.radio_update = Some(finish);
    services.radio_quiesce = Some(quiesce);
    services.radio_control = Some(control);
    // SAFETY: the descriptor and station operation table remain installed for the test.
    let services = unsafe { HostServices::open(Box::leak(Box::new(services))) }.unwrap();
    let configuration = station::prepare(
        &[(station::LOCAL, "radio", json!({}))],
        &[
            (
                station::LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                station::LOCAL,
                ResourceKind::TxAudio,
                "",
                json!({"preemphasis":{"enabled":true},"output_a_assignment":"composite"}),
            ),
            (
                station::LOCAL,
                ResourceKind::TxSignaling,
                "",
                json!({"ptt":{"source":"radio_interface_gpio"},"ctcss":{"enabled":true,"source":"dsp","frequency_hz":100.0}}),
            ),
        ],
    );
    let baseline = configuration
        .runtime()
        .radio
        .port(station::LOCAL.parse().unwrap())
        .unwrap()
        .clone();
    let mut host =
        Host::fixture_start(configuration, media(), services, Instant::now(), clock()).unwrap();
    let revision = host.radio_preparation.revision.clone().unwrap();
    let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    let bound = hardware(
        Interface {
            id: "usb".into(),
            label: "Fixture radio".into(),
            available: true,
            device_identifier: "usb".into(),
            serial: None,
            location: None,
            audio: Some(setup::AudioPair {
                alsa_card: 0,
                capture_index: 0,
                playback_index: 0,
                capture_channels: 1,
                playback_channels: 2,
            }),
            capabilities: Capabilities {
                ptt: true,
                cos: true,
                ..Capabilities::default()
            },
            control_pins: Vec::new(),
            usb_identity: None,
            presets: Vec::new(),
            recommended_preset: None,
            selected_preset: None,
            control_note: None,
        },
        true,
        None,
    );
    host.open_commissioning(
        session,
        bound,
        Settings::default(),
        baseline.clone(),
        revision,
    )
    .unwrap();
    (host, session, baseline)
}

fn provider_idle(host: &Host) {
    provider_ptt(host, false, None);
}

fn provider_ptt(host: &Host, keyed: bool, observed: Option<bool>) {
    let owner = host.commissioning.as_ref().unwrap();
    let context = ptr::from_ref(owner.callbacks.as_ref()).cast_mut().cast();
    // SAFETY: the ABI record contains scalar C fields; zero denotes idle.
    let mut feedback_record: abi::UrpRadioFeedback = unsafe { std::mem::zeroed() };
    feedback_record.struct_size = size_of::<abi::UrpRadioFeedback>() as u32;
    feedback_record.abi_version = abi::URP_RADIO_FEEDBACK_ABI_VERSION;
    feedback_record.generation_id = 1;
    feedback_record.request_id = 1;
    feedback_record.service_generation = 1;
    feedback_record.service_request_id = 1;
    feedback_record.flags =
        abi::URP_RADIO_FEEDBACK_REQUEST_VALID | abi::URP_RADIO_FEEDBACK_SERVICE_VALID;
    feedback_record.requested_ptt = u32::from(keyed);
    feedback_record.rendered_ptt = u32::from(keyed);
    feedback_record.serviced_ptt = u32::from(keyed);
    if let Some(observed) = observed {
        feedback_record.flags |=
            abi::URP_RADIO_FEEDBACK_READBACK_VALID | abi::URP_RADIO_FEEDBACK_ACQUISITION_VALID;
        feedback_record.readback_generation = 1;
        feedback_record.readback_request_id = 1;
        feedback_record.observed_ptt = u32::from(observed);
    }
    // SAFETY: the fixture lends the complete record and the live callback state.
    unsafe { feedback(context, &feedback_record) };
}

fn render(host: &Host) -> (u32, u32, bool) {
    let (keyed, signaling, samples) = rendered_pcm(host);
    (
        keyed,
        signaling,
        samples.iter().any(|sample| *sample != 0.0),
    )
}

fn rendered_pcm(host: &Host) -> (u32, u32, [f32; 48]) {
    let owner = host.commissioning.as_ref().unwrap();
    let context = ptr::from_ref(owner.callbacks.as_ref()).cast_mut().cast();
    let mut samples = [1.0; 48];
    let (mut keyed, mut signaling) = (0, 0);
    // SAFETY: the fixture lends complete writable PCM and scalar result spans.
    let code = unsafe {
        transmit(
            context,
            samples.as_mut_ptr(),
            48,
            &mut keyed,
            &mut signaling,
        )
    };
    assert_eq!(code, 0);
    (keyed, signaling, samples)
}

#[test]
fn commissioning_native_stop_clears_the_reference_and_receive_probe() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver::default();
    let (mut host, session, _) = begin(&driver);
    assert!(matches!(
        host.input_commissioning(session, Input::Test(TestSignal::Reference), None),
        Err(RuntimeError::Unavailable)
    ));
    provider_idle(&host);
    let initial = host
        .input_commissioning(session, Input::Test(TestSignal::Reference), None)
        .unwrap();
    assert_eq!(initial.observations.ptt_requested, Some(true));
    assert_eq!(render(&host), (1, 0, true));
    assert!(host.commissioning.as_ref().unwrap().temporary);
    assert!(matches!(
        host.input_commissioning(session, Input::Test(TestSignal::Carrier), None),
        Err(RuntimeError::Busy)
    ));
    let renewed = host
        .input_commissioning(session, Input::Keepalive, None)
        .unwrap();
    assert_eq!(renewed.observations.ptt_requested, Some(true));
    let stopped = host
        .input_commissioning(session, Input::Stop, None)
        .unwrap();
    assert_eq!(stopped.observations.ptt_requested, Some(false));
    assert_eq!(render(&host), (0, 0, false));
    assert!(!host.commissioning.as_ref().unwrap().temporary);

    let reading = host
        .input_commissioning(session, Input::Measure(Measurement::Noise), None)
        .unwrap();
    assert_eq!(reading.result.unwrap().kind, Measurement::Noise);
    let owner = host.commissioning.as_ref().unwrap();
    assert!(owner.temporary);
    assert_ne!(owner.callbacks.probe_request.load(Ordering::Acquire), 0);
    let stopped = host
        .input_commissioning(session, Input::Stop, None)
        .unwrap();
    assert!(stopped.result.is_none());
    let owner = host.commissioning.as_ref().unwrap();
    assert!(!owner.temporary);
    assert_eq!(owner.callbacks.probe_request.load(Ordering::Acquire), 0);
    assert!(driver.staged.load(Ordering::Acquire) >= 4);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_updates_keyed_ctcss_and_dekeys_on_device_mismatch() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver::default();
    let (mut host, session, mut profile) = begin(&driver);
    provider_idle(&host);
    let started = host
        .input_commissioning(session, Input::Test(TestSignal::Signaling), None)
        .unwrap();
    assert_eq!(render(&host), (1, 1, true));
    let settings = Settings {
        tx_signaling_level_dbfs: -17.5,
        ..started.settings
    };
    profile.settings.signals.tx.ctcss.level_dbfs = settings.tx_signaling_level_dbfs;
    let owner = host.commissioning.as_ref().unwrap();
    driver.callbacks.store(
        ptr::from_ref(owner.callbacks.as_ref()).cast_mut(),
        Ordering::Release,
    );
    let updated = host
        .input_commissioning(
            session,
            Input::Settings(settings.clone()),
            Some(profile.clone()),
        )
        .unwrap();
    driver.callbacks.store(ptr::null_mut(), Ordering::Release);
    assert_eq!(driver.keyed_stages.load(Ordering::Acquire), 1);
    assert_eq!(updated.settings, settings);
    assert_eq!(render(&host), (1, 1, true));
    let owner = host.commissioning.as_ref().unwrap();
    assert_eq!(owner.profile, profile);
    assert!(owner.temporary);

    let mut wrong_device = profile.clone();
    wrong_device.settings.interface.audio.device_identifier = "another-device".into();
    let settings = Settings {
        rx_gain_db: -1.0,
        ..settings
    };
    assert!(matches!(
        host.input_commissioning(session, Input::Settings(settings), Some(wrong_device)),
        Err(RuntimeError::Rejected)
    ));
    assert_eq!(render(&host), (0, 0, false));
    assert_eq!(host.commissioning.as_ref().unwrap().profile, profile);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_expiry_waits_for_quiescence_and_retries_saved_station() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver::default();
    let (mut host, session, baseline) = begin(&driver);
    provider_idle(&host);
    host.input_commissioning(session, Input::Test(TestSignal::Signaling), None)
        .unwrap();
    assert_eq!(render(&host), (1, 1, true));

    let device = host
        .leases
        .iter()
        .find(|(name, _)| name == station::LOCAL)
        .unwrap()
        .1
        .clone();
    assert!(device.lock().unwrap().worker.is_none());
    driver.hold_quiescence.store(true, Ordering::Release);
    // Expire the same deadline the commissioning watchdog compares, without sleeping.
    host.commissioning
        .as_ref()
        .unwrap()
        .callbacks
        .drive
        .lease_until
        .store(0, Ordering::Release);
    host.maintain_commissioning();
    assert!(host.commissioning.as_ref().unwrap().closing);
    assert_eq!(render(&host), (0, 0, false));
    assert!(device.lock().unwrap().worker.is_none());

    driver.hold_quiescence.store(false, Ordering::Release);
    fixture::RADIO_OPEN_RESULT.store(1, Ordering::Release);
    host.maintain_commissioning();
    assert!(host.commissioning.is_none());
    assert!(host.suspended_setup_port.as_ref().unwrap().restoring);
    assert!(device.lock().unwrap().worker.is_none());
    host.maintain_commissioning();
    assert!(host.suspended_setup_port.is_none());
    assert!(device.lock().unwrap().worker.is_some());
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(baseline.id),
        Some(&baseline)
    );
    assert!(matches!(
        host.input_commissioning(session, Input::Keepalive, None),
        Err(RuntimeError::MissingNode)
    ));
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_reports_reference_peak_and_qualified_receive() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver::default();
    let (mut host, session, _) = begin(&driver);
    let incumbent = Arc::clone(host.runtime.modular_configuration().unwrap());
    assert!(matches!(
        host.stage_radio_plans(&incumbent),
        Err(RuntimeError::Busy)
    ));
    let mut meters = Meters {
        input_peak: 0.25,
        ..Meters::default()
    };
    *driver.meters.lock().unwrap() = Some(meters);
    let deadline = Instant::now() + Duration::from_secs(2);
    while host
        .commissioning
        .as_ref()
        .unwrap()
        .callbacks
        .receive_ms
        .load(Ordering::Acquire)
        == 0
    {
        assert!(
            Instant::now() < deadline,
            "fixture has not completed a receive block"
        );
        std::thread::park_timeout(Duration::from_millis(1));
    }

    provider_idle(&host);
    host.input_commissioning(session, Input::Test(TestSignal::Reference), None)
        .unwrap();
    let (keyed, signal, pcm) = rendered_pcm(&host);
    assert_eq!((keyed, signal), (1, 0));
    meters.transmit_peak = pcm.into_iter().map(f32::abs).fold(0.0, f32::max);
    *driver.meters.lock().unwrap() = Some(meters);
    provider_ptt(&host, true, Some(true));
    let reading = host
        .input_commissioning(session, Input::Keepalive, None)
        .unwrap();
    assert_eq!(reading.observations.physical_ptt, Some(true));
    assert_eq!(reading.observations.ptt_requested, Some(true));
    assert!((reading.observations.tx_peak_dbfs.unwrap() + 10.5).abs() < 0.01);
    assert!((reading.observations.raw_peak_dbfs.unwrap() + 12.0412).abs() < 0.01);
    host.input_commissioning(session, Input::Stop, None)
        .unwrap();
    provider_ptt(&host, false, Some(false));

    meters.transmit_peak = 0.0;
    *driver.meters.lock().unwrap() = Some(meters);
    host.input_commissioning(session, Input::Measure(Measurement::Receive), None)
        .unwrap();
    std::thread::sleep(Duration::from_millis(FRESH_MS + 1));
    let read = |host: &mut Host| {
        host.input_commissioning(session, Input::Keepalive, None)
            .unwrap()
    };
    assert_eq!(
        read(&mut host).result.unwrap().state,
        MeasurementState::Running
    );

    meters.carrier = true;
    meters.output_peak = 0.2;
    *driver.meters.lock().unwrap() = Some(meters);
    let carrier_only = read(&mut host);
    assert_eq!(carrier_only.observations.squelch_open, Some(true));
    assert_eq!(
        carrier_only.result.unwrap().state,
        MeasurementState::Running
    );

    meters.carrier = false;
    *driver.meters.lock().unwrap() = Some(meters);
    assert_eq!(
        read(&mut host).result.unwrap().state,
        MeasurementState::Running
    );

    meters.carrier = true;
    meters.qualified = true;
    *driver.meters.lock().unwrap() = Some(meters);
    assert_eq!(
        read(&mut host).result.unwrap().state,
        MeasurementState::Running
    );

    meters.carrier = false;
    meters.qualified = false;
    *driver.meters.lock().unwrap() = Some(meters);
    assert_eq!(
        read(&mut host).result.unwrap().state,
        MeasurementState::Passed
    );

    meters.clipped = true;
    *driver.meters.lock().unwrap() = Some(meters);
    assert_eq!(read(&mut host).observations.adc_clipped, Some(true));
    *driver.meters.lock().unwrap() = None;
    let unavailable = read(&mut host).observations;
    assert_eq!(
        (
            unavailable.squelch_open,
            unavailable.raw_peak_dbfs,
            unavailable.adc_clipped
        ),
        (None, None, None)
    );
    assert_eq!(unavailable.ptt_requested, Some(false));
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

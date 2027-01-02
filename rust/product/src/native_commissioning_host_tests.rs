//! Native commissioning actions against the deterministic station driver.

use super::*;
use crate::{
    fixture::{self, station},
    host::tests::{clock, media},
    services::HostServices,
};
use rpt_advanced_core::config::resources::candidate::ResourceKind;
use std::{
    collections::VecDeque,
    sync::{Mutex, atomic::AtomicPtr},
};

#[derive(Clone, Copy, Default)]
struct Meters {
    carrier: bool,
    qualified: bool,
    qualified_code: Option<u32>,
    input_peak: f32,
    output_peak: f32,
    transmit_peak: f32,
    clipped: bool,
    discriminator_noise: Option<i32>,
    decoded_ctcss: bool,
    ctcss_peak_codes: u16,
    invalid_ctcss_peak: bool,
    external_ctcss: Option<bool>,
}

struct ReceiveEndpoint {
    callback: abi::rptadv_radio_receive_v3,
    context: usize,
    next_sample: u64,
}

#[derive(Default)]
struct Driver {
    staged: AtomicU32,
    keyed_stages: AtomicU32,
    activations: AtomicU32,
    callbacks: AtomicPtr<Callbacks>,
    hold_quiescence: AtomicBool,
    hold_readiness: AtomicBool,
    meters: Mutex<Option<Meters>>,
    mixer: Mutex<Option<u16>>,
    outputs: Mutex<Option<[u16; 2]>>,
    mixer_refused: AtomicBool,
    refuse_transmit_b: AtomicBool,
    manual_pcm: bool,
    radioless: bool,
    receive: Mutex<Option<ReceiveEndpoint>>,
    stage_replies: Mutex<VecDeque<i32>>,
    finish_replies: Mutex<VecDeque<i32>>,
    service_failed: AtomicBool,
    release_during_stage: Mutex<Option<f32>>,
}

unsafe extern "C" fn stage(context: *mut c_void, _: *mut c_void, _: *const c_void) -> i32 {
    // SAFETY: the fixture keeps its driver alive through every native station operation.
    let driver = unsafe { &*context.cast::<Driver>() };
    if let Some(tail) = driver.release_during_stage.lock().unwrap().take() {
        // Complete the old callback window before the staged change returns.
        driver.feed(true, [tail; 480]);
        driver.feed(false, [0.0; 480]);
        driver.feed(true, [0.0; 480]);
    }
    driver.staged.fetch_add(1, Ordering::AcqRel);
    // SAFETY: a test publishing this pointer retains the callback owner throughout staging.
    if let Some(callbacks) = unsafe { driver.callbacks.load(Ordering::Acquire).as_ref() }
        && callbacks.drive.active(callbacks.now()) == Some(TestDrive::CtcssReference)
    {
        driver.keyed_stages.fetch_add(1, Ordering::AcqRel);
    }
    driver
        .stage_replies
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or(0)
}

unsafe extern "C" fn finish(context: *mut c_void, _: *mut c_void, phase: u32) -> i32 {
    if phase == 1 {
        // SAFETY: the fixture retains the driver throughout the native station call.
        unsafe { &*context.cast::<Driver>() }
            .finish_replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(0)
    } else if phase == 2 {
        0
    } else {
        -1
    }
}

unsafe extern "C" fn quiesce(context: *mut c_void, _: *mut c_void) -> i32 {
    // SAFETY: the fixture keeps its driver alive until the native owner retires.
    i32::from(
        unsafe { &*context.cast::<Driver>() }
            .hold_quiescence
            .load(Ordering::Acquire),
    )
}

unsafe extern "C" fn ready(context: *mut c_void, _: *mut c_void) -> i32 {
    // SAFETY: the fixture retains the driver while the radio is activating.
    i32::from(
        unsafe { &*context.cast::<Driver>() }
            .hold_readiness
            .load(Ordering::Acquire),
    )
}

unsafe extern "C" fn service(context: *mut c_void, _: *mut c_void) -> i32 {
    // SAFETY: the fixture retains the driver for the life of each native radio.
    if unsafe { &*context.cast::<Driver>() }
        .service_failed
        .load(Ordering::Acquire)
    {
        -1
    } else {
        0
    }
}

unsafe extern "C" fn activate(
    context: *mut c_void,
    radio: *mut c_void,
    receive: abi::rptadv_radio_receive_v3,
    receive_context: *mut c_void,
    transmit: abi::rptadv_radio_transmit_v3,
    transmit_context: *mut c_void,
) -> i32 {
    // SAFETY: the fixture retains the driver through activation and detach.
    let driver = unsafe { &*context.cast::<Driver>() };
    driver.activations.fetch_add(1, Ordering::AcqRel);
    if driver.manual_pcm {
        *driver.receive.lock().unwrap() = Some(ReceiveEndpoint {
            callback: receive,
            context: receive_context as usize,
            next_sample: 0,
        });
        return 0;
    }
    // SAFETY: the unmodified fixture owns this radio and receives its original callbacks.
    unsafe {
        ((*fixture::host_descriptor()).radio_activate.unwrap())(
            context,
            radio,
            receive,
            receive_context,
            transmit,
            transmit_context,
        )
    }
}

impl Driver {
    fn advance_pcm_clock(&self, host: &mut Host, milliseconds: u64) {
        assert!(self.manual_pcm);
        // This fixture owns the only receive and transmit callback clock.
        let clock = &mut host.commissioning.as_mut().unwrap().callbacks.epoch;
        *clock = clock
            .checked_sub(Duration::from_millis(milliseconds))
            .unwrap();
    }

    // Let the receive probe expire while its wizard session remains active.
    // Calibration spans multiple lease renewals, even without a keyed signal.
    fn expire_receive_probe(&self, host: &mut Host) {
        let owner = host.commissioning.as_ref().unwrap();
        let mut remaining = owner
            .measurement
            .as_ref()
            .unwrap()
            .expires
            .saturating_sub(owner.callbacks.now());
        while remaining >= LEASE_MS / 2 {
            self.advance_pcm_clock(host, LEASE_MS / 2);
            let callbacks = &host.commissioning.as_ref().unwrap().callbacks;
            callbacks.drive.keepalive(callbacks.now());
            remaining -= LEASE_MS / 2;
        }
        self.advance_pcm_clock(host, remaining + 1);
    }

    fn feed(&self, keyed: bool, mut pcm: [f32; 480]) {
        self.feed_block(keyed, &mut pcm);
    }

    fn feed_block(&self, keyed: bool, pcm: &mut [f32]) {
        let mut capture = self.receive.lock().unwrap();
        let capture = capture.as_mut().unwrap();
        let metadata = fixture::receive_metadata(keyed, capture.next_sample, pcm.len() as u32);
        capture.next_sample += pcm.len() as u64;
        // SAFETY: manual PCM has one writer, and callers feed only while the host owns this reservation.
        assert_eq!(
            unsafe {
                capture.callback.unwrap()(
                    capture.context as *mut c_void,
                    &metadata.v1,
                    pcm.as_mut_ptr(),
                    pcm.len() as u32,
                )
            },
            0
        );
    }

    fn reject_receive(&self, fault: impl FnOnce(&mut abi::UrpNativeReceiveMetadata)) {
        let capture = self.receive.lock().unwrap();
        let capture = capture.as_ref().unwrap();
        let mut pcm = [0.25; 8];
        let mut metadata = fixture::receive_metadata(true, capture.next_sample, pcm.len() as u32);
        fault(&mut metadata.v1);
        // SAFETY: even rejected metadata is a fully initialized ABI record with a live buffer.
        assert_eq!(
            unsafe {
                capture.callback.unwrap()(
                    capture.context as *mut c_void,
                    &metadata.v1,
                    pcm.as_mut_ptr(),
                    pcm.len() as u32,
                )
            },
            -1
        );
    }

    fn digit(&self, low: f32, high: f32) {
        for frame in 0..12 {
            let pcm = std::array::from_fn(|index| {
                let t = (frame * 480 + index) as f32 * std::f32::consts::TAU / 48_000.0;
                0.1 * ((low * t).sin() + (high * t).sin())
            });
            self.feed(true, pcm);
        }
        for _ in 0..8 {
            self.feed(true, [0.0; 480]);
        }
    }
}

unsafe extern "C" fn control(
    context: *mut c_void,
    radio: *mut c_void,
    request: *mut abi::rptadv_radio_control_v1,
    sink: abi::rptadv_text_sink_v1,
    sink_context: *mut c_void,
) -> i32 {
    // SAFETY: the native call lends the complete request prefix and the driver remains live.
    let operation = unsafe { (*request).operation };
    let driver = unsafe { &*context.cast::<Driver>() };
    if operation == 2 {
        if driver.mixer_refused.load(Ordering::Acquire) {
            return -1;
        }
        let mut mixer = driver.mixer.lock().unwrap();
        let mut outputs = driver.outputs.lock().unwrap();
        // SAFETY: this is the request's bounded scalar maintenance operation.
        let command = unsafe { &mut (*request).command };
        if command.target == abi::URP_AST_MIXER_TRANSMIT_B
            && driver.refuse_transmit_b.load(Ordering::Acquire)
        {
            return -1;
        }
        let level = match command.target {
            abi::URP_AST_MIXER_RECEIVE => mixer.as_mut(),
            abi::URP_AST_MIXER_TRANSMIT_A => outputs.as_mut().map(|levels| &mut levels[0]),
            abi::URP_AST_MIXER_TRANSMIT_B => outputs.as_mut().map(|levels| &mut levels[1]),
            _ => None,
        };
        if let Some(level) = level {
            match command.command {
                abi::URP_AST_COMMAND_GET_MIXER => command.value = i64::from(*level),
                abi::URP_AST_COMMAND_SET_MIXER => match u16::try_from(command.value) {
                    Ok(value) => *level = value,
                    Err(_) => return -1,
                },
                _ => return -1,
            }
            return 0;
        }
    }
    if operation != abi::RPTADV_RADIO_CONTROL_PHYSICAL_STATUS {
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
    let Some(meters) = *driver.meters.lock().unwrap() else {
        return -7;
    };
    let report = unsafe { &mut *request.cast::<abi::rptadv_radio_physical_status_v1>() };
    report.accepted_abi_version = 1;
    report.status.running = 1;
    report.status.carrier_active = u32::from(meters.carrier);
    report.status.receiver_keyed = meters.qualified_code.unwrap_or(u32::from(meters.qualified));
    report.status.receive_input_peak = meters.input_peak;
    report.status.receive_output_peak = meters.output_peak;
    report.status.transmit_output_peak = meters.transmit_peak;
    report.status.receive_input_rail_samples = meters.clipped.into();
    report.status.ctcss_decode_index = if meters.decoded_ctcss { 0 } else { -1 };
    report.status.receive_ctcss_decoder_peak = if meters.invalid_ctcss_peak {
        f32::NAN
    } else {
        f32::from(meters.ctcss_peak_codes) / 32_768.0
    };
    report.status.subaudible_active = meters.external_ctcss.map_or(2, u32::from);
    if let Some(noise) = meters.discriminator_noise {
        report.status.receive_rssi_updated = 1;
        report.status.receive_rssi_peak = noise;
    }
    0
}

fn descriptor(driver: &Driver) -> &'static abi::rptadv_host_services_v11 {
    // SAFETY: the fixture's static descriptor is initialized and the driver outlives the host.
    let mut services = unsafe { fixture::host_descriptor().read() };
    let mut binding = station::BINDING.0;
    binding.stage_update = Some(stage);
    services.station_binding = Box::leak(Box::new(binding));
    services.context = ptr::from_ref(driver).cast_mut().cast();
    services.radio_update = Some(finish);
    services.radio_quiesce = Some(quiesce);
    services.radio_ready = Some(ready);
    services.radio_control = Some(control);
    services.radio_activate = Some(activate);
    services.radio_service = Some(service);
    Box::leak(Box::new(services))
}

fn configuration(driver: &Driver) -> crate::management::PreparedConfiguration {
    configuration_with(driver, &[(station::LOCAL, "radio", json!({}))], &[])
}

fn configuration_with(
    driver: &Driver,
    stations: &[(&str, &str, Value)],
    extra: &[(&str, ResourceKind, &str, Value)],
) -> crate::management::PreparedConfiguration {
    let actuator = if driver.radioless {
        "none"
    } else {
        "radio_interface_gpio"
    };
    let mut sections = vec![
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
            json!({"ptt":{"source":actuator},"ctcss":{"enabled":!driver.radioless,"source":"dsp","frequency_hz":100.0}}),
        ),
    ];
    sections.extend_from_slice(extra);
    station::prepare(stations, &sections)
}

fn bound(driver: &Driver) -> PortHardware {
    let playback_gain = driver.outputs.lock().unwrap().is_some();
    hardware(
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
                dsp_squelch: true,
                capture_gain: driver.mixer.lock().unwrap().is_some(),
                tx_a_gain: playback_gain,
                tx_b_gain: playback_gain,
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
        driver
            .radioless
            .then_some(setup::PresetId::AllScanRadioless),
    )
}

fn begin(driver: &Driver) -> (Host, ResourceId, RadioPortProfile) {
    // SAFETY: the descriptor and station operation table remain installed for the test.
    let services = unsafe { HostServices::open(descriptor(driver)) }.unwrap();
    let configuration = configuration(driver);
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
    let settings = if driver.radioless {
        Settings {
            cos_source: CosSource::Hardware,
            ..Settings::default()
        }
    } else {
        Settings::default()
    };
    host.open_commissioning(session, bound(driver), settings, baseline.clone(), revision)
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
fn commissioning_native_transmit_requires_fresh_idle_feedback_and_configured_signaling() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    profile.settings.signals.tx.ctcss.enabled = false;
    profile.settings.signals.tx.dcs.enabled = false;
    profile.settings.signals.tx.timeout_ms = 0;
    let settings = Settings {
        name: "Carrier-only fixture".into(),
        ..Settings::default()
    };
    host.input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    provider_idle(&host);
    assert!(matches!(
        host.input_commissioning(session, Input::Test(TestSignal::Signaling), None),
        Err(RuntimeError::Unavailable)
    ));
    assert_eq!(render(&host), (0, 0, false));

    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    assert!(matches!(
        host.input_commissioning(session, Input::Test(TestSignal::Carrier), None),
        Err(RuntimeError::Unavailable)
    ));
    assert_eq!(render(&host), (0, 0, false));

    provider_idle(&host);
    host.input_commissioning(session, Input::Test(TestSignal::Carrier), None)
        .unwrap();
    assert_eq!(render(&host), (1, 0, false));
    host.input_commissioning(session, Input::Stop, None)
        .unwrap();
    assert_eq!(render(&host), (0, 0, false));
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
fn commissioning_native_stops_keyed_output_after_incompatible_or_refused_live_update() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for wrong_port in [true, false] {
        let driver = Driver::default();
        let (mut host, session, baseline) = begin(&driver);
        provider_idle(&host);
        let live = host
            .input_commissioning(session, Input::Test(TestSignal::Signaling), None)
            .unwrap();
        assert_eq!(render(&host), (1, 1, true));
        let stages = driver.staged.load(Ordering::Acquire);
        let edit = Settings {
            tx_signaling_level_dbfs: -17.5,
            ..live.settings
        };
        let mut profile = host.commissioning.as_ref().unwrap().profile.clone();
        profile.settings.signals.tx.ctcss.level_dbfs = edit.tx_signaling_level_dbfs;
        if wrong_port {
            profile.id = station::SECOND_LOCAL.parse().unwrap();
        } else {
            *driver.stage_replies.lock().unwrap() = VecDeque::from([-1]);
        }
        let updated = host.input_commissioning(session, Input::Settings(edit), Some(profile));
        if wrong_port {
            assert!(matches!(updated, Err(RuntimeError::Rejected)));
            assert_eq!(driver.staged.load(Ordering::Acquire), stages);
        } else {
            assert!(matches!(updated, Err(RuntimeError::Preparation)));
            assert_eq!(driver.staged.load(Ordering::Acquire), stages + 1);
            assert!(host.commissioning.as_ref().unwrap().closing);
        }
        assert_eq!(render(&host), (0, 0, false));
        host.close_commissioning().unwrap();
        assert_eq!(
            host.runtime
                .modular_configuration()
                .unwrap()
                .radio
                .port(baseline.id),
            Some(&baseline)
        );
        assert!(host.fixture_stop(20));
    }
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
    let incumbent = Arc::clone(host.runtime.modular_configuration().unwrap());
    fixture::RADIO_OPEN_RESULT.store(1, Ordering::Release);
    assert!(matches!(
        host.stage_radio_plans(&incumbent),
        Err(RuntimeError::Busy)
    ));
    assert!(host.commissioning.is_none());
    assert!(host.suspended_setup_port.is_some());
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
fn commissioning_native_holds_saved_handoff_until_the_reopened_radio_is_ready() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver::default();
    let config = configuration(&driver);
    let saved = station::LOCAL.parse().unwrap();
    let profile = config.runtime().radio.port(saved).unwrap().clone();
    // SAFETY: the driver remains alive through every retained generation and shutdown.
    let services = unsafe { HostServices::open(descriptor(&driver)) }.unwrap();
    let mut host = Host::fixture_start(config, media(), services, Instant::now(), clock()).unwrap();
    let initial_activations = driver.activations.load(Ordering::Acquire);
    let revision = host.radio_preparation.revision.clone().unwrap();
    let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    let saved_lease = host
        .leases
        .iter()
        .find(|(name, _)| name == station::LOCAL)
        .unwrap()
        .1
        .clone();

    driver.hold_quiescence.store(true, Ordering::Release);
    assert!(matches!(
        host.open_commissioning(
            session,
            bound(&driver),
            Settings::default(),
            profile.clone(),
            revision.clone(),
        ),
        Err(RuntimeError::Busy)
    ));
    assert!(host.commissioning.is_none());
    assert!(matches!(
        host.close_commissioning(),
        Err(RuntimeError::Busy)
    ));
    let pending = host.suspended_setup_port.as_ref().unwrap();
    assert!(pending.restoring && !pending.reopened);
    assert!(saved_lease.lock().unwrap().worker.is_some());
    assert_eq!(
        driver.activations.load(Ordering::Acquire),
        initial_activations
    );

    driver.hold_readiness.store(true, Ordering::Release);
    driver.hold_quiescence.store(false, Ordering::Release);
    host.maintain_commissioning();
    let pending = host.suspended_setup_port.as_ref().unwrap();
    assert!(pending.restoring && pending.reopened);
    assert!(saved_lease.lock().unwrap().worker.is_some());
    assert!(matches!(
        host.open_commissioning(
            session,
            bound(&driver),
            Settings::default(),
            profile.clone(),
            revision,
        ),
        Err(RuntimeError::Busy)
    ));
    assert!(host.commissioning.is_none());
    assert_eq!(
        driver.activations.load(Ordering::Acquire),
        initial_activations + 1
    );
    assert!(matches!(
        host.close_commissioning(),
        Err(RuntimeError::Busy)
    ));
    assert_eq!(
        driver.activations.load(Ordering::Acquire),
        initial_activations + 1
    );

    driver.hold_readiness.store(false, Ordering::Release);
    host.maintain_commissioning();
    assert!(host.suspended_setup_port.is_none());
    assert_eq!(
        driver.activations.load(Ordering::Acquire),
        initial_activations + 1
    );
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(saved),
        Some(&profile)
    );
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

#[test]
fn commissioning_native_retries_clipped_noise_then_applies_voice_gain() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        mixer: Mutex::new(Some(650)),
        meters: Mutex::new(Some(Meters::default())),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    let feed_noise = || {
        let mut seed = 7_u32;
        for _ in 0..200 {
            let block = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 8) as f32 / 16_777_216.0 - 0.5) * 0.25
            });
            driver.feed(true, block);
        }
    };

    send(&mut host, Input::Measure(Measurement::Noise));
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    driver.feed(false, [0.0; 480]);
    feed_noise();
    let missing_adc = send(&mut host, Input::Keepalive);
    assert_eq!(
        missing_adc.result.unwrap().state,
        MeasurementState::NeedsVerification
    );
    assert!(missing_adc.observations.raw_peak_dbfs.is_none());
    assert!(missing_adc.observations.deemphasized_peak_dbfs.unwrap() < -18.0);
    assert_eq!(*driver.mixer.lock().unwrap(), Some(650));

    send(&mut host, Input::Measure(Measurement::Noise));
    *driver.meters.lock().unwrap() = Some(Meters {
        input_peak: 1.0,
        clipped: true,
        ..Meters::default()
    });
    driver.feed(false, [0.0; 480]);
    for _ in 0..200 {
        driver.feed(true, [1.0; 480]);
    }
    let retry = send(&mut host, Input::Keepalive);
    // A residual rail-level block during mixer settling must not enter the new probe.
    driver.feed(true, [1.0; 480]);
    assert_eq!(retry.settings.capture_gain, Some(459));
    assert_eq!(*driver.mixer.lock().unwrap(), Some(459));
    assert_eq!(retry.result.unwrap().state, MeasurementState::Running);

    driver.advance_pcm_clock(&mut host, FRESH_MS + 110);
    *driver.meters.lock().unwrap() = Some(Meters {
        input_peak: 0.25,
        ..Meters::default()
    });
    feed_noise();
    let checked = send(&mut host, Input::Keepalive);
    assert_eq!(
        checked.observations.receiver_noise,
        Some(ReceiverNoise::Broadband)
    );
    assert!(checked.observations.deemphasized_peak_dbfs.unwrap() < -18.0);
    assert_eq!(checked.result.unwrap().state, MeasurementState::Passed);

    send(&mut host, Input::Measure(Measurement::Voice));
    driver.feed(false, [0.0; 480]);
    let voiced =
        std::array::from_fn(|index| 0.025 * (std::f32::consts::TAU * index as f32 / 48.0).sin());
    for _ in 0..300 {
        driver.feed(true, voiced);
    }
    let trial = send(&mut host, Input::Keepalive);
    assert_eq!(
        trial.result.unwrap().prompt,
        Some(MeasurementPrompt::RecordVoice)
    );
    assert!(trial.observations.voice_lufs.is_none());
    let gain = host
        .commissioning
        .as_ref()
        .unwrap()
        .measurement
        .as_ref()
        .unwrap()
        .voice
        .trial_gain
        .unwrap();
    assert!(gain > trial.settings.rx_gain_db);
    let adjusted = voiced.map(|sample| sample * 10_f32.powf(gain as f32 / 20.0));
    for _ in 0..90 {
        driver.feed(true, adjusted);
    }
    driver.feed(false, [0.0; 480]);
    let voice = send(&mut host, Input::Keepalive);
    assert_eq!(voice.result.unwrap().state, MeasurementState::Passed);
    assert!(voice.settings.rx_gain_db > 0.0);
    assert!((voice.observations.voice_lufs.unwrap() + 23.0).abs() < 0.01);
    assert_eq!(
        host.commissioning
            .as_ref()
            .unwrap()
            .profile
            .rx_audio
            .input_gain_db,
        voice.settings.rx_gain_db
    );
    host.close_commissioning().unwrap();
    assert_eq!(*driver.mixer.lock().unwrap(), Some(650));
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_reverses_rejected_staging_and_provider_service_loss() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for service_loss in [false, true] {
        let driver = Driver::default();
        let (mut host, session, baseline) = begin(&driver);
        *driver.stage_replies.lock().unwrap() = VecDeque::from([2, 0]);
        *driver.finish_replies.lock().unwrap() = VecDeque::from([2, 0]);
        provider_idle(&host);
        host.input_commissioning(session, Input::Test(TestSignal::Reference), None)
            .unwrap();
        assert_eq!(render(&host), (1, 0, true));
        assert!(driver.stage_replies.lock().unwrap().is_empty());
        assert!(driver.finish_replies.lock().unwrap().is_empty());
        if service_loss {
            driver.service_failed.store(true, Ordering::Release);
            host.maintain_commissioning();
            driver.service_failed.store(false, Ordering::Release);
        } else {
            *driver.finish_replies.lock().unwrap() = VecDeque::from([-1]);
            assert!(matches!(
                host.input_commissioning(session, Input::Stop, None),
                Err(RuntimeError::Preparation)
            ));
        }
        assert_eq!(render(&host), (0, 0, false));
        assert!(host.commissioning.as_ref().unwrap().closing);
        host.maintain_commissioning();
        assert!(host.commissioning.is_none());
        assert!(host.suspended_setup_port.is_none());
        assert_eq!(
            host.runtime
                .modular_configuration()
                .unwrap()
                .radio
                .port(baseline.id),
            Some(&baseline)
        );
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn commissioning_native_falls_back_to_verified_hardware_carrier_from_silence() {
    use setup::MeasurementPrompt::{CloseSquelch, OpenSquelch};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        carrier: true,
        input_peak: 0.25,
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    driver.feed(false, [0.0; 480]);
    send(&mut host, Input::Measure(Measurement::Noise));
    for _ in 0..200 {
        driver.feed(true, [0.0; 480]);
    }
    let silent = send(&mut host, Input::Keepalive);
    assert_eq!(
        silent.observations.receiver_noise,
        Some(ReceiverNoise::Silence)
    );
    assert_eq!(
        silent.result.unwrap().state,
        MeasurementState::NeedsVerification
    );

    send(&mut host, Input::Measure(Measurement::Cos));
    std::thread::sleep(Duration::from_millis(FRESH_MS + 1));
    driver.feed(false, [0.0; 480]);
    assert_eq!(
        send(&mut host, Input::Keepalive).result.unwrap().prompt,
        Some(OpenSquelch)
    );
    meters.carrier = false;
    *driver.meters.lock().unwrap() = Some(meters);
    driver.feed(true, [0.05; 480]);
    assert_eq!(
        send(&mut host, Input::Keepalive).result.unwrap().prompt,
        Some(CloseSquelch)
    );
    meters.carrier = true;
    *driver.meters.lock().unwrap() = Some(meters);
    driver.feed(false, [0.0; 480]);
    let verified = send(&mut host, Input::Keepalive);
    assert_eq!(verified.result.unwrap().state, MeasurementState::Passed);
    assert_eq!(verified.settings.cos_source, CosSource::Hardware);
    assert!(verified.settings.cos_inverted);
    assert_eq!(verified.observations.hardware_cos_inverted, Some(true));
    assert_eq!(
        host.commissioning
            .as_ref()
            .unwrap()
            .profile
            .signals
            .rx
            .squelch
            .binding
            .source,
        SignalSource::SoundChipGpio
    );
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_stages_noise_squelch_and_saves_the_verified_threshold() {
    use setup::MeasurementPrompt::{KeyRadio, UnkeyRadio};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        input_peak: 0.25,
        discriminator_noise: Some(10_000),
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    driver.feed(false, [0.0; 480]);
    host.input_commissioning(session, Input::Measure(Measurement::Squelch), None)
        .unwrap();
    let read = |host: &mut Host| {
        driver.feed(false, [0.0; 480]);
        host.input_commissioning(session, Input::Keepalive, None)
            .unwrap()
    };
    std::thread::sleep(Duration::from_millis(SQUELCH_SAMPLE_MS + 2));
    assert_eq!(read(&mut host).settings.squelch_level, 500);
    std::thread::sleep(Duration::from_millis(FRESH_MS + 2));
    read(&mut host);
    std::thread::sleep(Duration::from_millis(SQUELCH_STABLE_MS + 2));
    assert_eq!(read(&mut host).result.unwrap().prompt, Some(KeyRadio));

    meters.carrier = true;
    *driver.meters.lock().unwrap() = Some(meters);
    read(&mut host);
    for _ in 0..DSP_VERIFY_MS / 300 {
        driver.advance_pcm_clock(&mut host, 300);
        read(&mut host);
    }
    assert_eq!(read(&mut host).result.unwrap().prompt, Some(UnkeyRadio));

    meters.carrier = false;
    *driver.meters.lock().unwrap() = Some(meters);
    read(&mut host);
    for _ in 0..DSP_VERIFY_MS / 300 {
        driver.advance_pcm_clock(&mut host, 300);
        read(&mut host);
    }
    let verified = read(&mut host);
    assert_eq!(verified.result.unwrap().state, MeasurementState::Passed);
    assert!(verified.observations.dsp_squelch_verified);
    assert_eq!(verified.settings.squelch_level, 844);
    assert!(verified.settings.deemphasis);
    assert_eq!(
        host.commissioning
            .as_ref()
            .unwrap()
            .profile
            .signals
            .rx
            .squelch
            .level,
        844
    );
    host.input_commissioning(session, Input::Measure(Measurement::Voice), None)
        .unwrap();
    let settings = Settings {
        squelch_level: 860,
        ..verified.settings
    };
    let mut profile = host.commissioning.as_ref().unwrap().profile.clone();
    profile.settings.signals.rx.squelch.level = 860;
    let edited = host
        .input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    assert_eq!(edited.settings.squelch_level, 860);
    assert!(!edited.observations.dsp_squelch_verified);
    assert!(edited.result.is_none());
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_requires_qualified_audio_instead_of_a_carrier_only() {
    use setup::MeasurementPrompt::{KeyRadio, UnkeyRadio, WaitForIdle};
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        input_peak: 0.25,
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    host.input_commissioning(session, Input::Measure(Measurement::Receive), None)
        .unwrap();
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    let observe = |host: &mut Host, meters: Meters| {
        *driver.meters.lock().unwrap() = Some(meters);
        driver.feed(meters.carrier, [0.0; 480]);
        host.input_commissioning(session, Input::Keepalive, None)
            .unwrap()
            .result
            .unwrap()
    };

    meters.qualified_code = Some(2);
    assert_eq!(observe(&mut host, meters).prompt, Some(WaitForIdle));
    meters.qualified_code = None;
    assert_eq!(observe(&mut host, meters).prompt, Some(KeyRadio));
    meters.carrier = true;
    meters.qualified = true;
    assert_eq!(observe(&mut host, meters).prompt, Some(KeyRadio));
    meters.output_peak = 0.25;
    assert_eq!(observe(&mut host, meters).prompt, Some(UnkeyRadio));
    meters.carrier = false;
    meters.qualified = false;
    assert_eq!(observe(&mut host, meters).state, MeasurementState::Passed);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_ignores_invalid_discriminator_reading_then_retires_on_refusal() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        input_peak: 0.25,
        discriminator_noise: Some(-1),
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, saved) = begin(&driver);
    host.input_commissioning(session, Input::Measure(Measurement::Squelch), None)
        .unwrap();
    let stages = driver.staged.load(Ordering::Acquire);
    driver.advance_pcm_clock(&mut host, SQUELCH_SAMPLE_MS + 1);
    driver.feed(false, [0.0; 480]);
    let invalid = host
        .input_commissioning(session, Input::Keepalive, None)
        .unwrap();
    assert_eq!(invalid.result.unwrap().state, MeasurementState::Running);
    assert_eq!(invalid.observations.squelch_open, Some(false));
    assert!(!invalid.observations.dsp_squelch_verified);
    assert_eq!(driver.staged.load(Ordering::Acquire), stages);

    meters.discriminator_noise = Some(10_000);
    *driver.meters.lock().unwrap() = Some(meters);
    *driver.stage_replies.lock().unwrap() = VecDeque::from([-1]);
    driver.feed(false, [0.0; 480]);
    host.maintain_commissioning();
    assert_eq!(driver.staged.load(Ordering::Acquire), stages + 1);
    assert!(host.commissioning.as_ref().unwrap().closing);
    assert_eq!(render(&host), (0, 0, false));
    host.maintain_commissioning();
    assert!(host.commissioning.is_none());
    assert!(host.suspended_setup_port.is_none());
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(saved.id),
        Some(&saved)
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_decodes_the_full_keypad_from_completed_pcm() {
    use setup::MeasurementPrompt::{KeyRadio, SendDigits, UnkeyRadio};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    send(&mut host, Input::Measure(Measurement::DtmfFull));
    driver.feed(false, [0.0; 480]);
    assert_eq!(
        send(&mut host, Input::Keepalive).result.unwrap().prompt,
        Some(KeyRadio)
    );
    driver.feed(true, [0.0; 480]);
    assert_eq!(
        send(&mut host, Input::Keepalive).result.unwrap().prompt,
        Some(SendDigits)
    );

    for low in [697.0, 770.0, 852.0, 941.0] {
        for high in [1209.0, 1336.0, 1477.0, 1633.0] {
            driver.digit(low, high);
            send(&mut host, Input::Keepalive);
        }
    }
    let keyed = send(&mut host, Input::Keepalive).result.unwrap();
    assert_eq!(keyed.received.concat(), "123A456B789C*0#D");
    assert_eq!(keyed.prompt, Some(UnkeyRadio));
    driver.digit(697.0, 1209.0);
    let repeated = send(&mut host, Input::Keepalive).result.unwrap();
    assert_eq!(repeated.state, MeasurementState::Running);
    assert_eq!(repeated.received.concat(), "123A456B789C*0#D");
    std::thread::sleep(Duration::from_millis(FRESH_MS + 2));
    driver.feed(false, [0.0; 480]);
    let passed = send(&mut host, Input::Keepalive).result.unwrap();
    assert_eq!(passed.state, MeasurementState::Passed);
    assert_eq!(passed.received.concat(), "123A456B789C*0#D");
    driver.digit(941.0, 1633.0);
    let after_pass = send(&mut host, Input::Keepalive).result.unwrap();
    assert_eq!(after_pass.state, MeasurementState::Passed);
    assert_eq!(after_pass.received.concat(), "123A456B789C*0#D");
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_verifies_a_ctcss_gain_trial_before_retaining_it() {
    use setup::MeasurementPrompt::{HoldCarrier, KeyRadio, UnkeyRadio};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        input_peak: 0.25,
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    let mut settings = Settings::default();
    settings.set_tone_families(ToneFamily::Ctcss, ToneFamily::None);
    profile.settings.signals.rx.ctcss.enabled = true;
    profile.settings.signals.rx.ctcss.binding.source = SignalSource::Dsp;
    host.input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    host.input_commissioning(session, Input::Measure(Measurement::Ctcss), None)
        .unwrap();
    let read = |host: &mut Host, meters: Meters| {
        *driver.meters.lock().unwrap() = Some(meters);
        driver.feed(meters.carrier, [0.0; 480]);
        host.input_commissioning(session, Input::Keepalive, None)
            .unwrap()
    };
    std::thread::sleep(Duration::from_millis(FRESH_MS + 2));
    assert_eq!(
        read(&mut host, meters).result.unwrap().prompt,
        Some(KeyRadio)
    );
    meters.carrier = true;
    meters.ctcss_peak_codes = 600;
    assert_eq!(
        read(&mut host, meters).result.unwrap().prompt,
        Some(HoldCarrier)
    );
    for _ in 0..2 {
        driver.advance_pcm_clock(&mut host, CTCSS_SETTLE_MS / 2 + 1);
        read(&mut host, meters);
    }
    std::thread::sleep(Duration::from_millis(CTCSS_LEVEL_WINDOW_MS + 2));
    assert_eq!(read(&mut host, meters).settings.ctcss_gain_db, 0.0);
    assert!(
        host.commissioning
            .as_ref()
            .unwrap()
            .measurement
            .as_ref()
            .unwrap()
            .ctcss
            .trial_gain_db
            .is_some()
    );

    meters.ctcss_peak_codes = 2400;
    meters.decoded_ctcss = true;
    for _ in 0..2 {
        driver.advance_pcm_clock(&mut host, CTCSS_SETTLE_MS / 2 + 1);
        read(&mut host, meters);
    }
    std::thread::sleep(Duration::from_millis(CTCSS_LEVEL_WINDOW_MS + 2));
    read(&mut host, meters);
    for _ in 0..DSP_VERIFY_MS / 300 {
        driver.advance_pcm_clock(&mut host, 300);
        read(&mut host, meters);
    }
    let locked = read(&mut host, meters);
    assert_eq!(locked.observations.ctcss_detected, Some(true));
    assert_eq!(locked.observations.ctcss_decoder_peak_codes, Some(2400.0));
    assert_eq!(locked.result.unwrap().prompt, Some(UnkeyRadio));
    assert_eq!(locked.settings.ctcss_gain_db, 0.0);

    meters.carrier = false;
    meters.decoded_ctcss = false;
    meters.ctcss_peak_codes = 0;
    for _ in 0..=DSP_VERIFY_MS / 300 {
        read(&mut host, meters);
        driver.advance_pcm_clock(&mut host, 300);
    }
    let verified = read(&mut host, meters);
    let gain = verified.settings.ctcss_gain_db;
    assert_eq!(verified.result.unwrap().state, MeasurementState::Passed);
    assert!((11.0..=12.0).contains(&gain));
    let owner = host.commissioning.as_ref().unwrap();
    assert_eq!(owner.profile.signals.rx.ctcss.gain_db, gain);
    assert!(!owner.temporary);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_clears_lost_ctcss_meter_evidence_before_confirming_lock() {
    use setup::MeasurementPrompt::{HoldCarrier, KeyRadio, UnkeyRadio};
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        input_peak: 0.25,
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    let mut settings = Settings::default();
    settings.set_tone_families(ToneFamily::Ctcss, ToneFamily::None);
    profile.settings.signals.rx.ctcss.enabled = true;
    profile.settings.signals.rx.ctcss.binding.source = SignalSource::Dsp;
    host.input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    host.input_commissioning(session, Input::Measure(Measurement::Ctcss), None)
        .unwrap();
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    let observe = |host: &mut Host, meters: Meters| {
        *driver.meters.lock().unwrap() = Some(meters);
        driver.feed(meters.carrier, [0.0; 480]);
        host.input_commissioning(session, Input::Keepalive, None)
            .unwrap()
    };
    assert_eq!(
        observe(&mut host, meters).result.unwrap().prompt,
        Some(KeyRadio)
    );

    meters.carrier = true;
    meters.ctcss_peak_codes = 2400;
    assert_eq!(
        observe(&mut host, meters).result.unwrap().prompt,
        Some(HoldCarrier)
    );
    for _ in 0..2 {
        driver.advance_pcm_clock(&mut host, CTCSS_SETTLE_MS / 2 + 1);
        observe(&mut host, meters);
    }
    driver.advance_pcm_clock(&mut host, CTCSS_LEVEL_WINDOW_MS + 1);
    let available = observe(&mut host, meters);
    assert_eq!(
        available.observations.ctcss_decoder_peak_codes,
        Some(2400.0)
    );
    assert_eq!(available.result.unwrap().prompt, Some(HoldCarrier));

    meters.decoded_ctcss = true;
    meters.invalid_ctcss_peak = true;
    let invalid = observe(&mut host, meters);
    assert_eq!(invalid.observations.ctcss_detected, Some(true));
    assert_eq!(invalid.observations.ctcss_decoder_peak_codes, None);
    driver.advance_pcm_clock(&mut host, CTCSS_LOCK_MS + 1);
    let still_missing = observe(&mut host, meters);
    assert_eq!(still_missing.result.unwrap().prompt, Some(HoldCarrier));

    meters.invalid_ctcss_peak = false;
    assert_eq!(
        observe(&mut host, meters).result.unwrap().prompt,
        Some(HoldCarrier)
    );
    driver.advance_pcm_clock(&mut host, CTCSS_LEVEL_WINDOW_MS + 1);
    observe(&mut host, meters);
    for _ in 0..DSP_VERIFY_MS / 300 {
        driver.advance_pcm_clock(&mut host, 300);
        observe(&mut host, meters);
    }
    let locked = observe(&mut host, meters);
    assert_eq!(locked.observations.ctcss_decoder_peak_codes, Some(2400.0));
    assert_eq!(locked.result.unwrap().prompt, Some(UnkeyRadio));
    meters.carrier = false;
    meters.decoded_ctcss = false;
    meters.ctcss_peak_codes = 0;
    for _ in 0..=DSP_VERIFY_MS / 300 {
        observe(&mut host, meters);
        driver.advance_pcm_clock(&mut host, 300);
    }
    let verified = observe(&mut host, meters);
    assert_eq!(verified.result.unwrap().state, MeasurementState::Passed);
    assert_eq!(verified.settings.ctcss_gain_db, 0.0);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_replays_the_tuning_keypad_and_retains_the_decoder_gain() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    let original = send(&mut host, Input::Measure(Measurement::Dtmf));
    driver.feed(false, [0.0; 480]);
    for (low, high) in [
        (697.0, 1209.0),
        (697.0, 1633.0),
        (941.0, 1633.0),
        (941.0, 1209.0),
    ] {
        driver.digit(low, high);
        send(&mut host, Input::Keepalive);
    }
    driver.feed(false, [0.0; 480]);
    let settling = send(&mut host, Input::Keepalive).result.unwrap();
    assert_eq!(settling.state, MeasurementState::Running);
    assert_eq!(settling.received.concat(), "1AD*");
    assert_eq!(settling.prompt, Some(MeasurementPrompt::WaitForIdle));
    std::thread::sleep(Duration::from_millis(DTMF_IDLE_SETTLE_MS + 2));
    driver.feed(false, [0.0; 480]);
    let fitted = send(&mut host, Input::Keepalive);
    assert_eq!(fitted.result.unwrap().state, MeasurementState::Passed);
    assert_eq!(fitted.settings.deemphasis, original.settings.deemphasis);
    assert_eq!(
        host.commissioning
            .as_ref()
            .unwrap()
            .profile
            .signals
            .rx
            .dtmf_gain_db,
        fitted.settings.dtmf_gain_db
    );
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_releases_the_port_if_mixer_restoration_is_refused() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for recover in [true, false] {
        let driver = Driver {
            mixer: Mutex::new(Some(650)),
            ..Driver::default()
        };
        let (mut host, session, baseline) = begin(&driver);
        let settings = Settings {
            capture_gain: Some(360),
            ..Settings::default()
        };
        host.input_commissioning(session, Input::Settings(settings), Some(baseline.clone()))
            .unwrap();
        assert_eq!(*driver.mixer.lock().unwrap(), Some(360));
        provider_idle(&host);
        host.input_commissioning(session, Input::Test(TestSignal::Reference), None)
            .unwrap();
        assert_eq!(render(&host), (1, 0, true));
        driver.mixer_refused.store(true, Ordering::Release);
        assert_eq!(host.close_commissioning(), Err(RuntimeError::Busy));
        assert_eq!(render(&host), (0, 0, false));
        if recover {
            driver.mixer_refused.store(false, Ordering::Release);
            host.close_commissioning().unwrap();
            assert_eq!(*driver.mixer.lock().unwrap(), Some(650));
        } else {
            std::thread::sleep(Duration::from_millis(252));
            assert_eq!(host.close_commissioning(), Err(RuntimeError::Preparation));
            assert_eq!(*driver.mixer.lock().unwrap(), Some(360));
        }
        assert!(host.commissioning.is_none());
        assert!(host.suspended_setup_port.is_none());
        assert_eq!(
            host.runtime
                .modular_configuration()
                .unwrap()
                .radio
                .port(baseline.id),
            Some(&baseline)
        );
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn commissioning_native_distinguishes_already_open_squelch_from_a_removed_uart() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver::default();
    let (mut host, session, baseline) = begin(&driver);
    let channel = commissioning_sa818::Channel {
        device: "/dev/rpt-fixture-removed-uart".into(),
        rx_hz: 446_000_000,
        offset_hz: 0,
        bandwidth: commissioning_sa818::Bandwidth::Narrow,
        squelch: 0,
        tx_tone: "0000".into(),
        rx_tone: "0000".into(),
    };
    assert!(channel.valid());
    assert!(matches!(
        host.input_commissioning(
            session,
            Input::Sa818Measure(Measurement::Voice, channel.clone()),
            None
        ),
        Err(RuntimeError::Rejected)
    ));
    let already_open = host
        .input_commissioning(
            session,
            Input::Sa818Measure(Measurement::Squelch, channel.clone()),
            None,
        )
        .unwrap();
    assert_eq!(already_open.result.unwrap().kind, Measurement::Squelch);
    assert!(host.commissioning.as_ref().unwrap().sa818_monitor.is_none());

    let needs_tuning = commissioning_sa818::Channel {
        squelch: 4,
        ..channel
    };
    assert!(matches!(
        host.input_commissioning(
            session,
            Input::Sa818Measure(Measurement::Squelch, needs_tuning),
            None
        ),
        Err(RuntimeError::Rejected)
    ));
    assert!(host.commissioning.as_ref().unwrap().sa818_monitor.is_some());
    assert_eq!(render(&host), (0, 0, false));
    assert_eq!(host.close_commissioning(), Err(RuntimeError::Preparation));
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(baseline.id),
        Some(&baseline)
    );
    assert!(host.suspended_setup_port.is_none());
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_retires_expired_receive_checks_when_the_uart_is_lost() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for kind in [Measurement::Squelch, Measurement::Cos] {
        let mut meters = Meters {
            input_peak: 0.25,
            discriminator_noise: Some(10_000),
            ..Meters::default()
        };
        let driver = Driver {
            manual_pcm: true,
            meters: Mutex::new(Some(meters)),
            ..Driver::default()
        };
        let (mut host, session, baseline) = begin(&driver);
        let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
        if kind == Measurement::Cos {
            send(&mut host, Input::Measure(Measurement::Squelch));
            driver.advance_pcm_clock(&mut host, SQUELCH_SAMPLE_MS + 1);
            driver.feed(false, [0.0; 480]);
            send(&mut host, Input::Keepalive);
            driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
            for (carrier, duration) in [
                (false, SQUELCH_STABLE_MS),
                (true, DSP_VERIFY_MS),
                (false, DSP_VERIFY_MS),
            ] {
                meters.carrier = carrier;
                *driver.meters.lock().unwrap() = Some(meters);
                driver.feed(carrier, [0.0; 480]);
                send(&mut host, Input::Keepalive);
                for _ in 0..duration.div_ceil(300) {
                    driver.advance_pcm_clock(&mut host, 300);
                    driver.feed(carrier, [0.0; 480]);
                    send(&mut host, Input::Keepalive);
                }
            }
            assert!(
                send(&mut host, Input::Keepalive)
                    .observations
                    .dsp_squelch_verified
            );
        }
        let started = send(&mut host, Input::Measure(kind));
        assert_eq!(started.result.unwrap().kind, kind);

        // Retain the acknowledged channel the way the host does when the tty disappears.
        // The Squelch probe had opened it, while the COS probe had suspended monitoring.
        let programmed = commissioning_sa818::Channel {
            device: "/dev/rpt-fixture-removed-uart".into(),
            rx_hz: 446_150_000,
            offset_hz: 0,
            bandwidth: commissioning_sa818::Bandwidth::Narrow,
            squelch: 5,
            tx_tone: "0000".into(),
            rx_tone: "0000".into(),
        };
        let owner = host.commissioning.as_mut().unwrap();
        owner.sa818_monitor = Some(programmed.clone());
        owner.sa818_monitor_suspended = kind == Measurement::Cos;
        driver.expire_receive_probe(&mut host);
        assert!(matches!(
            host.input_commissioning(session, Input::Keepalive, None),
            Err(RuntimeError::MissingNode)
        ));
        let owner = host.commissioning.as_ref().unwrap();
        assert!(owner.closing, "{kind:?}");
        assert_eq!(owner.sa818_monitor.as_ref(), Some(&programmed));
        assert!(!owner.sa818_monitor_suspended);
        assert_eq!(render(&host), (0, 0, false));
        assert_eq!(host.close_commissioning(), Err(RuntimeError::Preparation));
        assert!(host.commissioning.is_none());
        assert!(host.suspended_setup_port.is_none());
        assert_eq!(
            host.runtime
                .modular_configuration()
                .unwrap()
                .radio
                .port(baseline.id),
            Some(&baseline)
        );
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn commissioning_native_refuses_unsupported_receive_capabilities_without_opening_uart() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver::default();
    let config = configuration(&driver);
    let saved = config
        .runtime()
        .radio
        .port(station::LOCAL.parse().unwrap())
        .unwrap()
        .clone();
    // SAFETY: both the fixture's service description and the driver are live until shutdown.
    let services = unsafe { HostServices::open(descriptor(&driver)) }.unwrap();
    let mut host = Host::fixture_start(config, media(), services, Instant::now(), clock()).unwrap();
    let revision = host.radio_preparation.revision.clone().unwrap();
    let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    let mut hardware = bound(&driver);
    hardware.selected.capabilities.cos = false;
    hardware.selected.capabilities.dsp_squelch = false;
    host.open_commissioning(session, hardware, Settings::default(), saved, revision)
        .unwrap();
    let starts = driver.staged.load(Ordering::Acquire);
    assert!(matches!(
        host.input_commissioning(session, Input::Measure(Measurement::Cos), None),
        Err(RuntimeError::Unavailable)
    ));
    let offered = commissioning_sa818::Channel {
        device: "/dev/rpt-fixture-removed-uart".into(),
        rx_hz: 446_000_000,
        offset_hz: 0,
        bandwidth: commissioning_sa818::Bandwidth::Narrow,
        squelch: 4,
        tx_tone: "0000".into(),
        rx_tone: "0000".into(),
    };
    assert!(matches!(
        host.input_commissioning(
            session,
            Input::Sa818Measure(Measurement::Squelch, offered),
            None
        ),
        Err(RuntimeError::Rejected)
    ));
    let owner = host.commissioning.as_ref().unwrap();
    assert!(owner.sa818_monitor.is_none());
    assert!(owner.measurement.is_none());
    assert_eq!(driver.staged.load(Ordering::Acquire), starts);
    assert_eq!(render(&host), (0, 0, false));
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_plays_radioless_reference_without_an_rf_actuator() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        radioless: true,
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let owner = host.commissioning.as_ref().unwrap();
    assert!(!owner.hardware.selected.capabilities.ptt);
    assert_eq!(
        owner.profile.signals.tx.ptt.source,
        SignalSource::NoActuator
    );
    assert!(matches!(
        host.input_commissioning(session, Input::Test(TestSignal::Carrier), None),
        Err(RuntimeError::Unavailable)
    ));
    host.input_commissioning(session, Input::Test(TestSignal::Reference), None)
        .unwrap();
    let (_, signaling, pcm) = rendered_pcm(&host);
    let peak = pcm.into_iter().map(f32::abs).fold(0.0, f32::max);
    assert_eq!(signaling, 0);
    assert!((20.0 * peak.log10() + 24.0).abs() < 0.01);
    host.input_commissioning(session, Input::Stop, None)
        .unwrap();
    assert_eq!(render(&host), (0, 0, false));
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_qualifies_external_ctcss_and_routes_transmit_test_modes() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        input_peak: 0.25,
        ctcss_peak_codes: 2400,
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    let mut settings = Settings {
        rx_ctcss_source: setup::CtcssSource::External,
        ..Settings::default()
    };
    settings.set_tone_families(ToneFamily::Ctcss, ToneFamily::Dcs);
    profile.settings.signals.rx.ctcss.enabled = true;
    profile.settings.signals.rx.ctcss.binding.source = SignalSource::SoundChipGpio;
    profile.settings.signals.tx.ctcss.enabled = false;
    profile.settings.signals.tx.dcs.enabled = true;
    host.input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    host.input_commissioning(session, Input::Measure(Measurement::Ctcss), None)
        .unwrap();
    let read = |host: &mut Host, meters: Meters| {
        *driver.meters.lock().unwrap() = Some(meters);
        driver.feed(meters.carrier, [0.0; 480]);
        host.input_commissioning(session, Input::Keepalive, None)
            .unwrap()
    };
    std::thread::sleep(Duration::from_millis(FRESH_MS + 2));
    assert_eq!(read(&mut host, meters).observations.ctcss_detected, None);
    meters.external_ctcss = Some(false);
    assert_eq!(
        read(&mut host, meters).observations.ctcss_detected,
        Some(false)
    );
    meters.carrier = true;
    meters.external_ctcss = Some(true);
    let locked = read(&mut host, meters);
    assert_eq!(locked.observations.ctcss_detected, Some(true));
    assert_eq!(locked.observations.ctcss_decoder_peak_codes, None);
    std::thread::sleep(Duration::from_millis(CTCSS_LOCK_MS + 2));
    read(&mut host, meters);
    meters.carrier = false;
    meters.external_ctcss = Some(false);
    let verified = read(&mut host, meters);
    assert_eq!(verified.result.unwrap().state, MeasurementState::Passed);
    assert_eq!(verified.settings.ctcss_gain_db, 0.0);

    for (signal, expected) in [
        (TestSignal::Carrier, (1, 0, false)),
        (TestSignal::Signaling, (1, 1, false)),
        (TestSignal::Verify, (1, 1, true)),
    ] {
        provider_idle(&host);
        host.input_commissioning(session, Input::Test(signal), None)
            .unwrap();
        assert_eq!(render(&host), expected);
        host.input_commissioning(session, Input::Stop, None)
            .unwrap();
        assert_eq!(render(&host), (0, 0, false));
    }
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_preserves_discovered_identity_and_explicit_gpio_capabilities() {
    use commissioning_hardware::{AudioInterface, AudioPair, MixerCapabilities, UsbIdentity};
    use setup::PresetId;

    let pair = |product: Option<&str>| AudioInterface {
        device_identifier: "3-1".into(),
        usb_interface_path: "3-1:1.0".into(),
        serial: Some("ABC".into()),
        identity: Some(UsbIdentity {
            vendor_id: 0x0d8c,
            product_id: 0x013a,
            manufacturer: None,
            product: product.map(str::to_owned),
        }),
        audio: AudioPair {
            alsa_card_index: 1,
            capture_index: 2,
            playback_index: 3,
            input_channels: 1,
            output_channels: 2,
        },
        mixers: MixerCapabilities {
            adc_gain: true,
            dac_a_gain: false,
            dac_b_gain: true,
        },
    };
    let shari = physical_interface(pair(Some("SHARI")));
    assert_eq!(shari.recommended_preset, Some(PresetId::Shari));
    assert!(shari.available);
    assert_eq!(shari.location.as_deref(), Some("3-1:1.0"));
    assert!(shari.capabilities.capture_gain);
    assert!(!shari.capabilities.tx_a_gain);
    assert!(shari.capabilities.tx_b_gain);

    let signa = physical_interface(pair(Some("SignaLink USB")));
    assert!(!signa.available);
    assert!(!signa.capabilities.ptt);
    assert!(!signa.capabilities.cos);
    assert!(signa.presets.is_empty());
    assert!(signa.control_note.is_some());

    let generic = physical_interface(pair(None));
    assert_eq!(generic.label, "USB radio (3-1)");
    assert_eq!(generic.recommended_preset, None);
    let selected = hardware(generic, true, Some(PresetId::DingotelSph));
    assert_eq!(selected.selected.control_pins, ["3"]);
    assert_eq!(selected.interface["audio"]["usb_serial"], "ABC");
    assert_eq!(selected.interface["gpio"]["wiring_profile"], "sphusb");
}

#[test]
fn commissioning_native_discards_stale_meters_after_invalid_receive_metadata() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            carrier: true,
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let read = |host: &mut Host| {
        host.input_commissioning(session, Input::Keepalive, None)
            .unwrap()
            .observations
    };
    let faults: [fn(&mut abi::UrpNativeReceiveMetadata); 5] = [
        |metadata| metadata.abi_version += 1,
        |metadata| metadata.struct_size -= 1,
        |metadata| metadata.status = 1,
        |metadata| metadata.frame_count += 1,
        |metadata| metadata.raw_receiver_keyed = 2,
    ];
    for fault in faults {
        driver.feed(true, [0.25; 480]);
        assert_eq!(read(&mut host).squelch_open, Some(true));
        driver.reject_receive(fault);
        let unavailable = read(&mut host);
        assert_eq!(
            (unavailable.squelch_open, unavailable.raw_peak_dbfs),
            (None, None)
        );
    }
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_rejects_missing_and_oversized_callback_buffers() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let read = |host: &mut Host| {
        host.input_commissioning(session, Input::Keepalive, None)
            .unwrap()
    };
    let context = ptr::from_ref(host.commissioning.as_ref().unwrap().callbacks.as_ref())
        .cast_mut()
        .cast();
    let mut sample = 0.0;
    let oversized = MAXIMUM_FRAMES as u32 + 1;
    let one = fixture::receive_metadata(false, 0, 1);
    let oversized_metadata = fixture::receive_metadata(false, 0, oversized);
    // SAFETY: the complete record and sample are live. No context means no receiver.
    let missing = unsafe { receive(ptr::null_mut(), &one.v1, &mut sample, 1) };
    assert_eq!(missing, -1);
    // SAFETY: These are intentionally rejected calls. Both live records are complete,
    // and the callback must reject a missing or oversize buffer before reading PCM.
    assert_eq!(unsafe { receive(context, ptr::null(), &mut sample, 1) }, -1);
    for (metadata, pcm, frames) in [
        (&one.v1, ptr::null_mut(), 1),
        (&oversized_metadata.v1, &mut sample as *mut f32, oversized),
    ] {
        driver.feed(false, [0.25; 480]);
        assert!(read(&mut host).observations.raw_peak_dbfs.is_some());
        assert_eq!(unsafe { receive(context, metadata, pcm, frames) }, -1);
        assert!(read(&mut host).observations.raw_peak_dbfs.is_none());
    }

    let mut signaling = 1;
    // SAFETY: the single result output is intentionally unavailable; the callback must stop.
    assert_eq!(
        unsafe { transmit(context, &mut sample, 1, ptr::null_mut(), &mut signaling) },
        -1
    );
    for (pcm, frames) in [(ptr::null_mut(), 1), (&mut sample as *mut f32, oversized)] {
        let (mut keyed, mut signaling) = (1, 1);
        // SAFETY: flags are writable. A rejected buffer must not be read or written.
        assert_eq!(
            unsafe { transmit(context, pcm, frames, &mut keyed, &mut signaling) },
            -1
        );
        assert_eq!((keyed, signaling), (0, 0));
    }
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_reports_an_overfull_keypad_capture_without_fitting_it() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for block_size in [8, 480] {
        let driver = Driver {
            manual_pcm: true,
            meters: Mutex::new(Some(Meters {
                input_peak: 0.25,
                ..Meters::default()
            })),
            ..Driver::default()
        };
        let (mut host, session, _) = begin(&driver);
        let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
        send(&mut host, Input::Measure(Measurement::Dtmf));
        driver.feed(false, [0.0; 480]);
        let mut frames = vec![0.0; block_size];
        for _ in 0..(CAPTURE_SAMPLES / PROBE_PACKET + 33) {
            driver.feed_block(true, &mut frames);
        }
        let result = send(&mut host, Input::Keepalive);
        assert_eq!(
            result.result.unwrap().state,
            MeasurementState::NeedsVerification
        );
        assert_eq!(result.settings.dtmf_gain_db, 0.0);
        host.close_commissioning().unwrap();
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn commissioning_native_discards_completed_pcm_from_a_replaced_probe() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    send(&mut host, Input::Measure(Measurement::Dtmf));
    let token = host
        .commissioning
        .as_ref()
        .unwrap()
        .measurement
        .as_ref()
        .unwrap()
        .token;
    send(&mut host, Input::Measure(Measurement::Dtmf));
    let owner = host.commissioning.as_ref().unwrap();
    assert_ne!(owner.measurement.as_ref().unwrap().token, token);
    let now = owner.callbacks.now();
    // SAFETY: manual PCM owns the producer exclusively. These are the same old-token
    // blocks an already-running native callback can finish after the replacement.
    let probe = unsafe { &mut *owner.callbacks.probe.get() };
    probe.observe(token, false, &[0.0; 480], 1.0, now);
    probe.observe(token, true, &[0.05; 480], 1.0, now);
    send(&mut host, Input::Keepalive);
    let check = host
        .commissioning
        .as_ref()
        .unwrap()
        .measurement
        .as_ref()
        .unwrap();
    assert!(check.carrier.is_none());
    assert!(check.pcm.is_empty());

    driver.feed(false, [0.0; 480]);
    driver.feed(true, [0.05; 480]);
    send(&mut host, Input::Keepalive);
    let check = host
        .commissioning
        .as_ref()
        .unwrap()
        .measurement
        .as_ref()
        .unwrap();
    assert!(check.carrier.is_some_and(|(keyed, _)| keyed));
    assert_eq!(check.pcm.len(), 480);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_fits_detector_gain_without_disabling_receiver_deemphasis() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.02,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    profile.settings.rx_audio.deemphasis.enabled = true;
    for kind in [Measurement::Dtmf, Measurement::DtmfFull] {
        let mut trial = profile.clone();
        tune_receive(&mut trial, kind, false);
        assert!(trial.settings.rx_audio.deemphasis.enabled);
    }
    host.input_commissioning(
        session,
        Input::Settings(Settings {
            deemphasis: true,
            ..Settings::default()
        }),
        Some(profile),
    )
    .unwrap();
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    send(&mut host, Input::Measure(Measurement::Dtmf));
    driver.feed(false, [0.0; 480]);
    for (low, high) in [
        (697.0, 1209.0),
        (697.0, 1633.0),
        (941.0, 1633.0),
        (941.0, 1209.0),
    ] {
        for frame in 0..12 {
            let pcm = std::array::from_fn(|index| {
                let phase = (frame * 480 + index) as f32 * std::f32::consts::TAU / 48_000.0;
                0.001 * ((low * phase).sin() + (high * phase).sin())
            });
            driver.feed(true, pcm);
        }
        for _ in 0..10 {
            driver.feed(true, [0.0; 480]);
        }
        send(&mut host, Input::Keepalive);
    }
    driver.feed(false, [0.0; 480]);
    send(&mut host, Input::Keepalive);
    driver.advance_pcm_clock(&mut host, DTMF_IDLE_SETTLE_MS + 1);
    driver.feed(false, [0.0; 480]);
    let verified = send(&mut host, Input::Keepalive);
    assert_eq!(verified.result.unwrap().state, MeasurementState::Passed);
    assert!(verified.settings.dtmf_gain_db > 0.0);
    assert!(verified.settings.deemphasis);
    let owner = host.commissioning.as_ref().unwrap();
    assert!(owner.profile.rx_audio.deemphasis.enabled);
    let retained = send(&mut host, Input::Keepalive);
    assert_eq!(retained.settings, verified.settings);
    assert_eq!(retained.result.unwrap().state, MeasurementState::Passed);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_finishes_once_after_pending_retirement_and_restoration() {
    use crate::lifecycle::tests::{fixture_engine, fixture_stop};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver::default();
    let configuration = configuration(&driver);
    let saved = station::LOCAL.parse().unwrap();
    let profile = configuration.runtime().radio.port(saved).unwrap().clone();
    // SAFETY: the complete fixture descriptors and local driver stay live through fixture_stop.
    let engine = unsafe {
        fixture_engine(
            configuration,
            descriptor(&driver),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let revision = engine
        .run(|host| Ok(host.radio_preparation.revision.clone().unwrap()))
        .unwrap();
    let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    let bound = bound(&driver);
    engine
        .commissioning_open_native(
            session,
            bound.clone(),
            Settings::default(),
            profile.clone(),
            revision.clone(),
        )
        .unwrap();

    assert_eq!(
        engine.commissioning_close_native(saved),
        Err(RuntimeError::MissingNode)
    );
    assert!(matches!(
        engine.commissioning_finish_native(saved),
        Err(RuntimeError::MissingNode)
    ));
    let programmed = commissioning_sa818::Channel {
        device: "/dev/ttyUSB127".into(),
        rx_hz: 446_150_000,
        offset_hz: 0,
        bandwidth: commissioning_sa818::Bandwidth::Narrow,
        squelch: 5,
        tx_tone: "0000".into(),
        rx_tone: "0000".into(),
    };
    let suspended_channel = programmed.clone();
    engine
        .run(move |host| {
            let owner = host.commissioning.as_mut().unwrap();
            assert_eq!(owner.settings.cos_source, CosSource::Dsp);
            // The guided DSP check passed and a hardware COS check has already
            // restored the full programmed channel on the serial peer.
            owner.dsp_squelch_verified = true;
            owner.sa818_monitor = Some(suspended_channel);
            owner.sa818_monitor_suspended = true;
            Ok(())
        })
        .unwrap();
    driver.hold_quiescence.store(true, Ordering::Release);
    assert!(matches!(
        engine.commissioning_finish_native(session),
        Err(RuntimeError::Busy)
    ));
    driver.hold_quiescence.store(false, Ordering::Release);
    // Service the retired radio before the caller retries finish.
    engine
        .run(move |host| {
            host.maintain_commissioning();
            let pending = host.commissioning.as_ref().unwrap();
            assert_eq!(pending.id, session);
            assert!(pending.finishing);
            Ok(())
        })
        .unwrap();
    fixture::RADIO_OPEN_RESULT.store(1, Ordering::Release);
    assert!(matches!(
        engine.commissioning_finish_native(session),
        Err(RuntimeError::Busy)
    ));
    assert_eq!(
        engine.commissioning_close_native(saved),
        Err(RuntimeError::MissingNode)
    );
    let finished = engine.commissioning_finish_native(session).unwrap();
    assert_eq!(finished.interface, bound.interface);
    assert_eq!(finished.sa818_restore, Some(programmed.clone()));
    assert!(matches!(
        engine.commissioning_finish_native(session),
        Err(RuntimeError::MissingNode)
    ));
    assert_eq!(
        engine
            .run(move |host| Ok(host
                .runtime
                .modular_configuration()
                .unwrap()
                .radio
                .port(saved)
                .cloned()))
            .unwrap(),
        Some(profile.clone())
    );

    let next_session = "8584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    engine
        .commissioning_open_native(
            next_session,
            bound,
            Settings::default(),
            profile.clone(),
            revision,
        )
        .unwrap();
    engine
        .run(move |host| {
            let owner = host.commissioning.as_mut().unwrap();
            // The completed DSP and hardware probes left the original group on the radio.
            owner.dsp_squelch_verified = true;
            owner.sa818_monitor = Some(programmed);
            owner.sa818_monitor_suspended = true;
            Ok(())
        })
        .unwrap();
    let mut hardware_profile = profile;
    hardware_profile.settings.signals.rx.squelch.binding.source = SignalSource::SoundChipGpio;
    let manual = engine
        .commissioning_input_native(
            next_session,
            Input::Settings(Settings {
                cos_source: CosSource::Hardware,
                ..Settings::default()
            }),
            Some(hardware_profile),
        )
        .unwrap();
    assert_eq!(manual.settings.cos_source, CosSource::Hardware);
    assert!(manual.observations.dsp_squelch_verified);
    let finished = engine.commissioning_finish_native(next_session).unwrap();
    assert!(finished.sa818_restore.is_none());
    assert_eq!(fixture_stop(), 0);
}

#[test]
fn commissioning_native_retires_a_keyed_draft_after_its_revision_changes() {
    use crate::lifecycle::tests::{fixture_engine, fixture_stop};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Arc::new(Driver::default());
    let configuration = configuration(&driver);
    let saved = station::LOCAL.parse().unwrap();
    let baseline = configuration.runtime().radio.port(saved).unwrap().clone();
    // SAFETY: the complete fixture descriptors and shared driver stay live through fixture_stop.
    let engine = unsafe {
        fixture_engine(
            configuration,
            descriptor(&driver),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let revision = engine
        .run(|host| Ok(host.radio_preparation.revision.clone().unwrap()))
        .unwrap();
    let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    let selected = bound(&driver);
    engine
        .commissioning_open_native(
            session,
            selected.clone(),
            Settings::default(),
            baseline.clone(),
            revision.clone(),
        )
        .unwrap();
    let pending = Arc::clone(&driver);
    engine
        .run(move |host| {
            provider_idle(host);
            host.input_commissioning(session, Input::Test(TestSignal::Reference), None)?;
            assert_eq!(render(host), (1, 0, true));
            pending.hold_quiescence.store(true, Ordering::Release);
            host.radio_preparation.revision = Some("fixture-new-configuration".into());
            host.maintain_commissioning();
            assert!(host.commissioning.as_ref().unwrap().closing);
            assert_eq!(render(host), (0, 0, false));
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        engine.commissioning_finish_native(session),
        Err(RuntimeError::Busy)
    ));
    driver.hold_quiescence.store(false, Ordering::Release);
    engine
        .run(move |host| {
            host.maintain_commissioning();
            assert!(host.commissioning.is_none());
            assert!(host.suspended_setup_port.is_none());
            assert_eq!(
                host.runtime
                    .modular_configuration()
                    .unwrap()
                    .radio
                    .port(saved),
                Some(&baseline)
            );
            assert!(matches!(
                host.open_commissioning(session, selected, Settings::default(), baseline, revision),
                Err(RuntimeError::Busy)
            ));
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        engine.commissioning_finish_native(session),
        Err(RuntimeError::MissingNode)
    ));
    assert_eq!(fixture_stop(), 0);
}

#[test]
fn commissioning_native_changes_both_output_gains_while_keyed_and_releases_after_failure() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        outputs: Mutex::new(Some([500, 620])),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    provider_idle(&host);
    let running = host
        .input_commissioning(session, Input::Test(TestSignal::Signaling), None)
        .unwrap();
    let staged = driver.staged.load(Ordering::Acquire);
    let next = Settings {
        tx_a_gain: Some(425),
        tx_b_gain: Some(490),
        ..running.settings
    };
    let live = host
        .input_commissioning(session, Input::Settings(next.clone()), None)
        .unwrap();
    assert_eq!(*driver.outputs.lock().unwrap(), Some([425, 490]));
    assert_eq!(driver.staged.load(Ordering::Acquire), staged);
    assert_eq!(live.settings, next);
    assert_eq!(render(&host), (1, 1, true));

    driver.mixer_refused.store(true, Ordering::Release);
    let rejected = Settings {
        tx_b_gain: Some(760),
        ..next
    };
    assert!(matches!(
        host.input_commissioning(session, Input::Settings(rejected), None),
        Err(RuntimeError::Unavailable)
    ));
    assert_eq!(render(&host), (0, 0, false));
    assert!(host.commissioning.as_ref().unwrap().closing);
    driver.mixer_refused.store(false, Ordering::Release);
    host.maintain_commissioning();
    assert!(host.commissioning.is_none());
    assert!(host.suspended_setup_port.is_none());
    assert_eq!(*driver.outputs.lock().unwrap(), Some([500, 620]));
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_restores_first_dac_when_the_second_refuses_a_profile_edit() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        outputs: Mutex::new(Some([500, 620])),
        ..Driver::default()
    };
    let (mut host, session, saved) = begin(&driver);
    provider_idle(&host);
    let running = host
        .input_commissioning(session, Input::Test(TestSignal::Signaling), None)
        .unwrap();
    assert_eq!(render(&host), (1, 1, true));
    let stages = driver.staged.load(Ordering::Acquire);
    let next = Settings {
        rx_gain_db: running.settings.rx_gain_db + 3.0,
        tx_a_gain: Some(425),
        tx_b_gain: Some(490),
        ..running.settings
    };
    let mut profile = host.commissioning.as_ref().unwrap().profile.clone();
    profile.settings.rx_audio.input_gain_db = next.rx_gain_db;

    driver.refuse_transmit_b.store(true, Ordering::Release);
    assert!(matches!(
        host.input_commissioning(session, Input::Settings(next), Some(profile)),
        Err(RuntimeError::Unavailable)
    ));
    assert_eq!(driver.staged.load(Ordering::Acquire), stages + 1);
    assert_eq!(*driver.outputs.lock().unwrap(), Some([425, 620]));
    assert_eq!(render(&host), (0, 0, false));
    assert!(host.commissioning.as_ref().unwrap().closing);

    driver.refuse_transmit_b.store(false, Ordering::Release);
    host.maintain_commissioning();
    assert!(host.commissioning.is_none());
    assert!(host.suspended_setup_port.is_none());
    assert_eq!(*driver.outputs.lock().unwrap(), Some([500, 620]));
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(saved.id),
        Some(&saved)
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_rechecks_a_live_polarity_change_with_the_same_probe() {
    use setup::MeasurementPrompt::{OpenSquelch, WaitForIdle};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    let mut settings = Settings {
        cos_source: CosSource::Hardware,
        ..Settings::default()
    };
    profile.settings.signals.rx.squelch.binding.source = SignalSource::SoundChipGpio;
    host.input_commissioning(
        session,
        Input::Settings(settings.clone()),
        Some(profile.clone()),
    )
    .unwrap();
    host.input_commissioning(session, Input::Measure(Measurement::Cos), None)
        .unwrap();
    std::thread::sleep(Duration::from_millis(FRESH_MS + 2));
    driver.feed(false, [0.0; 480]);
    let initial = host
        .input_commissioning(session, Input::Keepalive, None)
        .unwrap();
    assert_eq!(initial.result.unwrap().prompt, Some(OpenSquelch));
    let original = host
        .commissioning
        .as_ref()
        .unwrap()
        .measurement
        .as_ref()
        .unwrap()
        .token;

    settings.cos_inverted = true;
    profile.settings.signals.rx.squelch.binding.inverted = true;
    assert!(matches!(
        host.input_commissioning(session, Input::Settings(settings.clone()), None),
        Err(RuntimeError::Rejected)
    ));
    let updated = host
        .input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    assert!(updated.settings.cos_inverted);
    assert_eq!(updated.result.unwrap().prompt, Some(WaitForIdle));
    let check = host
        .commissioning
        .as_ref()
        .unwrap()
        .measurement
        .as_ref()
        .unwrap();
    assert_eq!(check.token, original);
    assert!(check.idle_cos.is_none());
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_honors_the_saved_stations_ptt_fan_interlock() {
    use crate::site::backends::endpoint::tests::{backends, physical_fixture};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let _physical = physical_fixture();
    for (enabled_scope, enabled, mode, names_radio, protects_radio) in [
        (true, true, "ptt", true, true),
        (true, true, "ptt", false, false),
        (true, false, "ptt", true, false),
        (true, true, "temperature", true, false),
        (false, true, "ptt", true, false),
    ] {
        let driver = Driver::default();
        let scope_id = if enabled_scope {
            station::LOCAL
        } else {
            station::SECOND_LOCAL
        };
        let stations = [
            (station::LOCAL, "radio", json!({})),
            (station::SECOND_LOCAL, "standby", json!({"enabled":false})),
        ];
        let mut fan = json!({
            "enabled":enabled,
            "output":"cooler",
            "mode":mode,
            "ptt_nodes":if names_radio {vec!["radio"]} else {vec![]}
        });
        if mode == "temperature" {
            fan["temperature_sensor"] = json!("board-temp");
            fan["temperature_curve"] = json!([
                {"temperature":30,"duty":0.25},
                {"temperature":45,"duty":1.0}
            ]);
        }
        let config = configuration_with(
            &driver,
            if enabled_scope {
                &stations[..1]
            } else {
                &stations
            },
            &[
                (
                    scope_id,
                    ResourceKind::Output,
                    "cooler",
                    json!({"enabled":true,"source":{"type":"hwmon","device":"fixture","channel":"pwm1"}}),
                ),
                (
                    scope_id,
                    ResourceKind::Sensor,
                    "board-temp",
                    json!({"enabled":true,"source":{"type":"hwmon","device":"fixture","channel":"temp1_input"}}),
                ),
                (scope_id, ResourceKind::Fan, "fan", fan),
            ],
        );
        let id = station::LOCAL.parse().unwrap();
        if !enabled_scope {
            let scope = &config.runtime().scopes[&ResourceScope::Port(scope_id.parse().unwrap())];
            assert!(!scope.metadata.enabled);
            assert!(scope.equipment.settings.fans.iter().any(|fan| fan.enabled));
        }
        let profile = config.runtime().radio.port(id).unwrap().clone();
        // SAFETY: the native driver and static callbacks live through the test's complete stop.
        let services = unsafe { HostServices::open(descriptor(&driver)) }.unwrap();
        let mut host = Host::fixture_start_with_site(
            config,
            media(),
            services,
            Instant::now(),
            clock(),
            Some(backends()),
        )
        .unwrap();
        let revision = host.radio_preparation.revision.clone().unwrap();
        let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
        host.open_commissioning(
            session,
            bound(&driver),
            Settings::default(),
            profile,
            revision,
        )
        .unwrap();
        provider_idle(&host);
        let offered = host.input_commissioning(session, Input::Test(TestSignal::Reference), None);
        if protects_radio {
            assert!(matches!(offered, Err(RuntimeError::Busy)));
            assert_eq!(render(&host), (0, 0, false));
        } else {
            offered.unwrap();
            assert_eq!(render(&host), (1, 0, true));
        }
        host.close_commissioning().unwrap();
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn commissioning_native_restores_the_saved_radio_after_activation_fails() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver::default();
    let config = configuration(&driver);
    let saved = station::LOCAL.parse().unwrap();
    let profile = config.runtime().radio.port(saved).unwrap().clone();
    // SAFETY: the native driver and static callbacks live through the test's complete stop.
    let services = unsafe { HostServices::open(descriptor(&driver)) }.unwrap();
    let mut host = Host::fixture_start(config, media(), services, Instant::now(), clock()).unwrap();
    let revision = host.radio_preparation.revision.clone().unwrap();
    let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    let bound = bound(&driver);
    assert!(matches!(
        host.open_commissioning(
            session,
            bound.clone(),
            Settings::default(),
            profile.clone(),
            "retired-revision".into()
        ),
        Err(RuntimeError::Busy)
    ));
    let mut different = bound.clone();
    different.selected.serial = Some("changed-device".into());
    assert!(matches!(
        host.open_commissioning(
            session,
            different,
            Settings::default(),
            profile.clone(),
            revision.clone()
        ),
        Err(RuntimeError::Rejected)
    ));
    assert!(host.commissioning.is_none());
    assert!(host.suspended_setup_port.is_none());
    fixture::RADIO_ACTIVATE_RESULT.store(1, Ordering::Release);
    assert!(matches!(
        host.open_commissioning(
            session,
            bound,
            Settings::default(),
            profile.clone(),
            revision
        ),
        Err(RuntimeError::Device)
    ));
    assert!(host.commissioning.as_ref().unwrap().closing);
    assert_eq!(render(&host), (0, 0, false));
    assert!(host.suspended_setup_port.is_some());
    host.maintain_commissioning();
    assert!(host.commissioning.is_none());
    assert!(host.suspended_setup_port.is_none());
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(saved),
        Some(&profile)
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_times_out_silent_noise_and_rejects_clipped_voice() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters::default())),
        ..Driver::default()
    };
    let (mut host, session, baseline) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    send(&mut host, Input::Measure(Measurement::Noise));
    driver.advance_pcm_clock(&mut host, receive_check_window(Measurement::Noise) + 1);
    driver.feed(false, [0.0; 480]);
    let silent = send(&mut host, Input::Keepalive);
    assert_eq!(
        silent.observations.receiver_noise,
        Some(ReceiverNoise::Silence)
    );
    assert_eq!(
        silent.result.unwrap().state,
        MeasurementState::NeedsVerification
    );

    send(&mut host, Input::Measure(Measurement::Voice));
    driver.feed(false, [0.0; 480]);
    let tones =
        std::array::from_fn(|index| 0.06 * (std::f32::consts::TAU * index as f32 / 48.0).sin());
    for _ in 0..320 {
        driver.feed(true, tones);
    }
    *driver.meters.lock().unwrap() = Some(Meters {
        input_peak: 1.0,
        clipped: true,
        ..Meters::default()
    });
    driver.feed(false, [0.0; 480]);
    let clipped = send(&mut host, Input::Keepalive);
    assert_eq!(
        clipped.result.unwrap().state,
        MeasurementState::NeedsVerification
    );
    assert_eq!(clipped.observations.adc_clipped, Some(true));
    assert!(clipped.observations.voice_lufs.is_some());
    assert_eq!(clipped.settings.rx_gain_db, baseline.rx_audio.input_gain_db);

    *driver.meters.lock().unwrap() = Some(Meters {
        input_peak: 0.25,
        ..Meters::default()
    });
    send(&mut host, Input::Measure(Measurement::Voice));
    driver.feed(false, [0.0; 480]);
    for _ in 0..320 {
        driver.feed(true, tones.map(|sample| sample * 0.25));
    }
    *driver.stage_replies.lock().unwrap() = VecDeque::from([-1]);
    assert!(matches!(
        host.input_commissioning(session, Input::Keepalive, None),
        Err(RuntimeError::MissingNode)
    ));
    assert!(host.commissioning.as_ref().unwrap().closing);
    assert_eq!(render(&host), (0, 0, false));
    host.maintain_commissioning();
    assert!(host.commissioning.is_none());
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(baseline.id),
        Some(&baseline)
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_observes_voice_again_after_a_short_burst_and_drains_carrier_backlog() {
    use setup::MeasurementPrompt::{KeyRadio, SendDigits, WaitForIdle};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    send(&mut host, Input::Measure(Measurement::Voice));
    let speech =
        std::array::from_fn(|index| 0.06 * (std::f32::consts::TAU * index as f32 / 48.0).sin());
    driver.feed(false, [0.0; 480]);
    for _ in 0..5 {
        driver.feed(true, speech);
    }
    driver.feed(false, [0.0; 480]);
    let short = send(&mut host, Input::Keepalive);
    assert_eq!(short.result.unwrap().prompt, Some(KeyRadio));
    assert!(short.observations.voice_lufs.is_none());

    for _ in 0..320 {
        driver.feed(true, speech);
    }
    driver.feed(false, [0.0; 480]);
    let full = send(&mut host, Input::Keepalive);
    assert_eq!(full.result.unwrap().state, MeasurementState::Passed);
    assert!(full.observations.voice_lufs.is_some());
    driver.feed(true, [1.0; 480]);
    driver.feed(false, [0.0; 480]);
    let later = send(&mut host, Input::Keepalive);
    assert_eq!(later.observations.voice_lufs, full.observations.voice_lufs);

    send(&mut host, Input::Measure(Measurement::Dtmf));
    driver.feed(false, [0.0; 480]);
    for _ in 0..40 {
        driver.feed(true, [0.0; 480]);
        driver.feed(false, [0.0; 480]);
    }
    let backlog = send(&mut host, Input::Keepalive).result.unwrap();
    assert_eq!(backlog.state, MeasurementState::Running);
    assert!(backlog.received.is_empty());
    driver.feed(false, [0.0; 480]);
    let idle = send(&mut host, Input::Keepalive).result.unwrap();
    assert_eq!(idle.prompt, Some(WaitForIdle));
    driver.feed(true, [0.0; 480]);
    let resumed = send(&mut host, Input::Keepalive).result.unwrap();
    assert_eq!(resumed.prompt, Some(SendDigits));
    assert!(resumed.received.is_empty());
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_retires_ctcss_after_a_refused_trial_or_restore() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for (refuse_trial, clip) in [(true, false), (false, true), (false, false)] {
        let driver = Driver {
            manual_pcm: true,
            ..Driver::default()
        };
        let (mut host, session, baseline) = begin(&driver);
        let mut profile = baseline.clone();
        let mut settings = Settings::default();
        settings.set_tone_families(ToneFamily::Ctcss, ToneFamily::None);
        profile.settings.signals.rx.ctcss.enabled = true;
        profile.settings.signals.rx.ctcss.binding.source = SignalSource::Dsp;
        host.input_commissioning(session, Input::Settings(settings), Some(profile))
            .unwrap();
        host.input_commissioning(session, Input::Measure(Measurement::Ctcss), None)
            .unwrap();
        let feedback = |host: &mut Host, meters: Meters| {
            *driver.meters.lock().unwrap() = Some(meters);
            driver.feed(meters.carrier, [0.0; 480]);
            host.input_commissioning(session, Input::Keepalive, None)
        };
        driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
        let mut meters = Meters {
            input_peak: 0.25,
            ..Meters::default()
        };
        feedback(&mut host, meters).unwrap();
        meters.carrier = true;
        meters.ctcss_peak_codes = 600;
        feedback(&mut host, meters).unwrap();
        for _ in 0..2 {
            driver.advance_pcm_clock(&mut host, CTCSS_SETTLE_MS / 2 + 1);
            feedback(&mut host, meters).unwrap();
        }
        driver.advance_pcm_clock(&mut host, CTCSS_LEVEL_WINDOW_MS + 1);

        if !refuse_trial {
            feedback(&mut host, meters).unwrap();
            assert!(host.commissioning.as_ref().unwrap().temporary);
            if !clip {
                let owner = host.commissioning.as_ref().unwrap();
                let original_gain = owner.settings.ctcss_gain_db;
                driver.expire_receive_probe(&mut host);
                let expired = feedback(&mut host, meters).unwrap();
                assert_eq!(
                    expired.result.unwrap().state,
                    MeasurementState::NeedsVerification
                );
                assert_eq!(expired.settings.ctcss_gain_db, original_gain);
                assert!(!host.commissioning.as_ref().unwrap().temporary);
                assert_eq!(render(&host), (0, 0, false));
                host.close_commissioning().unwrap();
                assert!(host.fixture_stop(20));
                continue;
            }
            meters.clipped = clip;
        }
        *driver.stage_replies.lock().unwrap() = VecDeque::from([-1]);
        assert!(matches!(
            feedback(&mut host, meters),
            Err(RuntimeError::MissingNode)
        ));
        assert!(host.commissioning.as_ref().unwrap().closing);
        assert_eq!(render(&host), (0, 0, false));
        host.maintain_commissioning();
        assert!(host.commissioning.is_none());
        assert!(host.suspended_setup_port.is_none());
        assert_eq!(
            host.runtime
                .modular_configuration()
                .unwrap()
                .radio
                .port(baseline.id),
            Some(&baseline)
        );
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn commissioning_native_bounds_a_provider_that_never_finishes_staging() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for finish in [false, true] {
        let driver = Driver::default();
        let (mut host, session, baseline) = begin(&driver);
        let replies = if finish {
            &driver.finish_replies
        } else {
            &driver.stage_replies
        };
        *replies.lock().unwrap() = std::iter::repeat_n(2, 128).collect();
        provider_idle(&host);
        assert!(matches!(
            host.input_commissioning(session, Input::Test(TestSignal::Reference), None),
            Err(RuntimeError::Preparation)
        ));
        assert_eq!(render(&host), (0, 0, false));
        assert!(host.commissioning.as_ref().unwrap().closing);
        host.maintain_commissioning();
        assert!(host.commissioning.is_none());
        assert!(host.suspended_setup_port.is_none());
        assert_eq!(
            host.runtime
                .modular_configuration()
                .unwrap()
                .radio
                .port(baseline.id),
            Some(&baseline)
        );
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn commissioning_native_bounds_adc_noise_retry_by_gain_time_and_attempts() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for (start, delay, repeats, expected) in [
        (16, 0, 1, 16),
        (
            650,
            receive_check_window(Measurement::Noise) - 2_000,
            1,
            650,
        ),
        (650, 0, u32::from(NOISE_RETRIES) + 1, 161),
    ] {
        let driver = Driver {
            manual_pcm: true,
            mixer: Mutex::new(Some(start)),
            meters: Mutex::new(Some(Meters {
                input_peak: if start == 16 { 0.25 } else { 1.0 },
                ..Meters::default()
            })),
            ..Driver::default()
        };
        let (mut host, session, _) = begin(&driver);
        host.input_commissioning(session, Input::Measure(Measurement::Noise), None)
            .unwrap();
        driver.advance_pcm_clock(&mut host, delay);
        for attempt in 0..repeats {
            if attempt > 0 {
                driver.advance_pcm_clock(&mut host, 101);
            }
            for _ in 0..200 {
                driver.feed(true, [if start == 16 { 1.0 } else { 0.25 }; 480]);
            }
            let reading = host
                .input_commissioning(session, Input::Keepalive, None)
                .unwrap();
            let last = attempt + 1 == repeats;
            assert_eq!(
                reading.result.unwrap().state,
                if last {
                    MeasurementState::NeedsVerification
                } else {
                    MeasurementState::Running
                }
            );
            if last {
                assert_eq!(reading.settings.capture_gain, Some(expected));
                assert_eq!(*driver.mixer.lock().unwrap(), Some(expected));
            }
        }
        host.close_commissioning().unwrap();
        assert_eq!(*driver.mixer.lock().unwrap(), Some(start));
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn commissioning_native_retires_after_a_failed_automatic_adc_gain_read() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        mixer: Mutex::new(Some(650)),
        meters: Mutex::new(Some(Meters {
            input_peak: 1.0,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, baseline) = begin(&driver);
    host.input_commissioning(session, Input::Measure(Measurement::Noise), None)
        .unwrap();
    for _ in 0..200 {
        driver.feed(true, [0.25; 480]);
    }
    driver.mixer_refused.store(true, Ordering::Release);
    assert!(matches!(
        host.input_commissioning(session, Input::Keepalive, None),
        Err(RuntimeError::MissingNode)
    ));
    assert!(host.commissioning.as_ref().unwrap().closing);
    driver.mixer_refused.store(false, Ordering::Release);
    host.maintain_commissioning();
    assert!(host.commissioning.is_none());
    assert!(host.suspended_setup_port.is_none());
    assert_eq!(*driver.mixer.lock().unwrap(), Some(650));
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(baseline.id),
        Some(&baseline)
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_uses_verified_cos_after_filtered_noise_and_dsp_expiry() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        carrier: true,
        input_peak: 0.25,
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    profile.settings.rx_audio.deemphasis.enabled = true;
    let settings = Settings {
        deemphasis: true,
        ..Settings::default()
    };
    host.input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    send(&mut host, Input::Measure(Measurement::Cos));
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    for pin_high in [true, false, true] {
        meters.carrier = pin_high;
        *driver.meters.lock().unwrap() = Some(meters);
        driver.feed(!pin_high, [0.0; 480]);
        send(&mut host, Input::Keepalive);
    }
    let verified = send(&mut host, Input::Keepalive);
    assert_eq!(verified.observations.hardware_cos_inverted, Some(true));
    assert_eq!(verified.settings.cos_source, CosSource::Dsp);
    assert!(verified.settings.deemphasis);

    send(&mut host, Input::Measure(Measurement::Noise));
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    for block in 0..200 {
        let pcm = std::array::from_fn(|sample| {
            let t = (block * 480 + sample) as f32 * std::f32::consts::TAU / 48_000.0;
            [850.0, 1050.0, 1250.0, 1450.0]
                .into_iter()
                .map(|hz| 0.04 * (hz * t).sin())
                .sum()
        });
        driver.feed(true, pcm);
    }
    assert_eq!(
        send(&mut host, Input::Keepalive)
            .observations
            .receiver_noise,
        Some(ReceiverNoise::Filtered)
    );

    send(&mut host, Input::Measure(Measurement::Squelch));
    driver.expire_receive_probe(&mut host);
    driver.feed(false, [0.0; 480]);
    let fallback = send(&mut host, Input::Keepalive);
    assert_eq!(
        fallback.result.unwrap().state,
        MeasurementState::NotApplicable
    );
    assert_eq!(fallback.settings.cos_source, CosSource::Hardware);
    assert!(fallback.settings.cos_inverted);
    assert!(!fallback.settings.deemphasis);
    let owner = host.commissioning.as_ref().unwrap();
    assert_eq!(
        owner.profile.signals.rx.squelch.binding.source,
        SignalSource::SoundChipGpio
    );
    assert!(owner.profile.signals.rx.squelch.binding.inverted);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_uses_hardware_cos_directly_after_inconclusive_filtered_noise() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters::default();
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    let settings = Settings {
        deemphasis: true,
        ..Settings::default()
    };
    profile.settings.rx_audio.deemphasis.enabled = true;
    host.input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    send(&mut host, Input::Measure(Measurement::Noise));
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    for block in 0..200 {
        let pcm = std::array::from_fn(|sample| {
            let t = (block * 480 + sample) as f32 * std::f32::consts::TAU / 48_000.0;
            [850.0, 1050.0, 1250.0, 1450.0]
                .into_iter()
                .map(|hz| 0.04 * (hz * t).sin())
                .sum()
        });
        driver.feed(true, pcm);
    }
    let filtered = send(&mut host, Input::Keepalive);
    assert_eq!(
        filtered.result.unwrap().state,
        MeasurementState::NeedsVerification
    );
    assert_eq!(
        filtered.observations.receiver_noise,
        Some(ReceiverNoise::Filtered)
    );
    assert_eq!(filtered.observations.raw_peak_dbfs, None);
    assert!(filtered.observations.deemphasized_peak_dbfs.is_some());
    assert!(filtered.settings.deemphasis);

    send(&mut host, Input::Measure(Measurement::Cos));
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    meters.input_peak = 0.25;
    for carrier in [false, true, false] {
        meters.carrier = carrier;
        *driver.meters.lock().unwrap() = Some(meters);
        driver.feed(carrier, [0.0; 480]);
        send(&mut host, Input::Keepalive);
    }
    let fallback = send(&mut host, Input::Keepalive);
    assert_eq!(fallback.result.unwrap().state, MeasurementState::Passed);
    assert!(fallback.observations.hardware_cos_verified);
    assert_eq!(fallback.settings.cos_source, CosSource::Hardware);
    assert!(!fallback.settings.deemphasis);
    let owner = host.commissioning.as_ref().unwrap();
    assert!(!owner.profile.rx_audio.deemphasis.enabled);
    assert_eq!(
        owner.profile.signals.rx.squelch.binding.source,
        SignalSource::SoundChipGpio
    );
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_keeps_verified_dsp_during_cos_probe_and_rejects_uart_loss() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        input_peak: 0.25,
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, saved) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    let sense = |host: &mut Host, observation: Meters| {
        *driver.meters.lock().unwrap() = Some(observation);
        driver.feed(observation.carrier, [0.0; 480]);
        send(host, Input::Keepalive)
    };
    send(&mut host, Input::Measure(Measurement::Voice));
    let manual = send(&mut host, Input::Measure(Measurement::Cos));
    assert_eq!(manual.settings.cos_source, CosSource::Dsp);
    assert!(!manual.observations.hardware_cos_verified);

    send(&mut host, Input::Measure(Measurement::Squelch));
    driver.expire_receive_probe(&mut host);
    let expired = sense(&mut host, meters);
    assert_eq!(
        expired.result.unwrap().state,
        MeasurementState::NeedsVerification
    );
    assert_eq!(expired.settings.cos_source, CosSource::Dsp);
    assert!(!expired.observations.hardware_cos_verified);

    send(&mut host, Input::Measure(Measurement::Squelch));
    meters.discriminator_noise = Some(10_000);
    driver.advance_pcm_clock(&mut host, SQUELCH_SAMPLE_MS + 1);
    sense(&mut host, meters);
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    for (carrier, duration) in [
        (false, SQUELCH_STABLE_MS),
        (true, DSP_VERIFY_MS),
        (false, DSP_VERIFY_MS),
    ] {
        meters.carrier = carrier;
        sense(&mut host, meters);
        for _ in 0..duration.div_ceil(300) {
            driver.advance_pcm_clock(&mut host, 300);
            sense(&mut host, meters);
        }
    }
    let verified = sense(&mut host, meters);
    assert_eq!(verified.result.unwrap().state, MeasurementState::Passed);
    assert!(verified.observations.dsp_squelch_verified);
    assert_eq!(verified.settings.squelch_level, 844);
    assert!(verified.settings.deemphasis);

    send(&mut host, Input::Measure(Measurement::Cos));
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    for carrier in [true, false, true] {
        meters.carrier = carrier;
        sense(&mut host, meters);
    }
    let kept = sense(&mut host, meters);
    assert_eq!(kept.result.unwrap().state, MeasurementState::Passed);
    assert_eq!(kept.observations.hardware_cos_inverted, Some(true));
    assert!(kept.observations.dsp_squelch_verified);
    assert_eq!(kept.settings, verified.settings);
    let owner = host.commissioning.as_ref().unwrap();
    assert!(!owner.temporary);
    assert_eq!(
        owner.profile.signals.rx.squelch.binding.source,
        SignalSource::Dsp
    );
    let dsp_profile = owner.profile.clone();

    let programmed = commissioning_sa818::Channel {
        device: "/dev/rpt-fixture-removed-uart".into(),
        rx_hz: 446_150_000,
        offset_hz: 0,
        bandwidth: commissioning_sa818::Bandwidth::Narrow,
        squelch: 5,
        tx_tone: "0000".into(),
        rx_tone: "0000".into(),
    };
    assert!(matches!(
        host.input_commissioning(
            session,
            Input::Sa818Measure(Measurement::Noise, programmed.clone()),
            None,
        ),
        Err(RuntimeError::Rejected)
    ));
    let owner = host.commissioning.as_ref().unwrap();
    assert!(owner.dsp_squelch_verified);
    assert_eq!(owner.sa818_monitor.as_ref(), Some(&programmed));
    let voice = send(&mut host, Input::Measure(Measurement::Voice));
    assert_eq!(voice.result.unwrap().kind, Measurement::Voice);
    assert!(voice.observations.dsp_squelch_verified);
    assert_eq!(voice.settings, kept.settings);
    let outsider = station::SECOND_LOCAL.parse().unwrap();
    assert!(matches!(
        host.input_commissioning(outsider, Input::Stop, None),
        Err(RuntimeError::MissingNode)
    ));
    let owner = host.commissioning.as_ref().unwrap();
    assert_eq!(owner.measurement.as_ref().unwrap().kind, Measurement::Voice);
    assert_eq!(owner.sa818_monitor.as_ref(), Some(&programmed));
    assert!(!owner.sa818_monitor_suspended);
    let stages = driver.staged.load(Ordering::Acquire);
    let changed = kept
        .settings
        .update(
            json!({"cos_source":"hardware"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap();
    let mut hardware_profile = dsp_profile.clone();
    hardware_profile.settings.signals.rx.squelch.binding.source = SignalSource::SoundChipGpio;
    assert!(matches!(
        host.input_commissioning(session, Input::Settings(changed), Some(hardware_profile)),
        Err(RuntimeError::Rejected)
    ));
    assert_eq!(driver.staged.load(Ordering::Acquire), stages + 1);
    let owner = host.commissioning.as_ref().unwrap();
    assert!(owner.closing);
    assert_eq!(owner.settings, kept.settings);
    assert_eq!(owner.profile, dsp_profile);
    assert_eq!(render(&host), (0, 0, false));
    assert_eq!(host.close_commissioning(), Err(RuntimeError::Preparation));
    assert!(host.suspended_setup_port.is_none());
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(saved.id),
        Some(&saved)
    );
    assert!(host.fixture_stop(20));
}

impl Host {
    pub(crate) fn fixture_commissioning_device_claims() {
        use setup::{Backend, ManualSelection, PresetId};

        fn device<'a>(devices: &'a [Interface], identifier: &str) -> &'a Interface {
            devices
                .iter()
                .find(|entry| entry.device_identifier == identifier)
                .expect("complete fixture pair")
        }

        assert_eq!(
            std::env::var("RPTADV_TEST_COMMISSIONING_AUDIO").as_deref(),
            Ok("claims")
        );
        let _serial = fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let saved = station::LOCAL.parse().unwrap();
        let missing = station::SECOND_LOCAL.parse().unwrap();
        let published = Selection::Existing {
            existing_port: saved,
        };
        let usb = |selector: &str| Selection::Manual {
            manual: ManualSelection {
                backend: Backend::Usb,
                device_identifier: selector.into(),
            },
        };
        let discovered = |selector: &str, preset| Selection::Discovered {
            interface_id: selector.into(),
            preset,
        };

        {
            let driver = Driver::default();
            // SAFETY: the fixture driver remains live until the host completes shutdown.
            let services = unsafe { HostServices::open(descriptor(&driver)) }.unwrap();
            let runtime = Runtime::idle();
            runtime.configuration_gate().store(true, Ordering::Release);
            let mut host =
                Host::management_only(media(), services, Instant::now(), runtime).unwrap();
            assert!(host.runtime.modular_configuration().is_none());
            let devices = host.inventory_commissioning(None).unwrap();
            assert_eq!(devices.len(), 2);
            assert!(device(&devices, "3-1").available);
            assert!(device(&devices, "3-2").available);
            assert!(host.fixture_stop(20));
        }

        for (backend, mode, selector, serial, enabled) in [
            ("radio_interface", "exact", "3-1", "", true),
            ("radio_interface", "exact", "3-1:1.0", "", true),
            ("radio_interface", "exact", "", "ABC", true),
            (
                "radio_interface",
                "automatic_lowest_alsa_card",
                "",
                "",
                true,
            ),
            ("alsa", "exact", "hw:1,0", "", true),
            (
                "network_hub",
                "automatic_lowest_alsa_card",
                "3-1",
                "ABC",
                true,
            ),
            ("radio_interface", "exact", "3-1", "", false),
        ] {
            let driver = Driver::default();
            let config = station::prepare(
                &[(station::LOCAL, "radio", json!({"enabled":enabled}))],
                &[(
                    station::LOCAL,
                    ResourceKind::Interface,
                    "",
                    json!({
                        "audio":{"backend":backend,"device_selection":mode,"device_identifier":selector,"usb_serial":serial}
                    }),
                )],
            );
            let profile = config.runtime().radio.port(saved).unwrap().clone();
            // SAFETY: the fixture supplies immutable descriptors and a live test driver through stop.
            let services = unsafe { HostServices::open(descriptor(&driver)) }.unwrap();
            let mut host =
                Host::fixture_start(config, media(), services, Instant::now(), clock()).unwrap();
            let devices = host.inventory_commissioning(None).unwrap();
            assert_eq!(devices.len(), 2);
            let incumbent = device(&devices, "3-1");
            let alternate = device(&devices, "3-2");
            if backend == "network_hub" {
                assert!(incumbent.available && alternate.available);
                assert!(matches!(
                    host.bind_commissioning(&published),
                    Err(RuntimeError::Unavailable)
                ));
                assert!(host.fixture_stop(20));
                continue;
            }
            assert_eq!(incumbent.serial.as_deref(), Some("ABC"));
            assert_eq!(incumbent.location.as_deref(), Some("3-1:1.0"));
            assert_eq!(alternate.serial.as_deref(), Some("DEF"));
            assert_eq!(alternate.location.as_deref(), Some("3-2:1.0"));
            assert_eq!(
                incumbent.available, !enabled,
                "{backend} {mode} {selector} {serial}"
            );
            assert_eq!(alternate.available, mode != "automatic_lowest_alsa_card");
            assert!(
                host.inventory_commissioning(Some(saved))
                    .unwrap()
                    .iter()
                    .all(|entry| entry.available)
            );
            assert!(matches!(
                host.bind_commissioning(&Selection::Existing {
                    existing_port: missing
                }),
                Err(RuntimeError::MissingNode)
            ));

            if mode == "automatic_lowest_alsa_card" {
                assert!(matches!(
                    host.bind_commissioning(&published),
                    Err(RuntimeError::MissingNode)
                ));
                assert!(matches!(
                    host.bind_commissioning(&usb("3-2")),
                    Err(RuntimeError::Busy)
                ));
            } else {
                let matched = host.bind_commissioning(&published).unwrap();
                assert_eq!(matched.selected.audio.as_ref().unwrap().alsa_card, 1);
                assert_eq!(matched.interface["audio"]["backend"], backend);
                let matched = host.bind_commissioning(&usb("3-2:1.0")).unwrap();
                assert_eq!(matched.selected.audio.as_ref().unwrap().alsa_card, 2);
            }

            if enabled {
                assert!(matches!(
                    host.bind_commissioning(&usb("3-1:1.0")),
                    Err(RuntimeError::Busy)
                ));
            } else {
                assert!(matches!(
                    host.bind_commissioning(&discovered("usb:3-1", Some(PresetId::Aioc))),
                    Err(RuntimeError::Rejected)
                ));
                assert!(matches!(
                    host.bind_commissioning(&usb("missing")),
                    Err(RuntimeError::MissingNode)
                ));
                let hardware = host.bind_commissioning(&usb("3-1:1.0")).unwrap();
                assert_eq!(hardware.selected.device_identifier, "3-1");
                let mut preview = profile;
                preview.settings.interface.audio.usb_serial = "ABC".into();
                let revision = host.radio_preparation.revision.clone().unwrap();
                host.open_commissioning(missing, hardware, Settings::default(), preview, revision)
                    .unwrap();
                let devices = host.inventory_commissioning(Some(saved)).unwrap();
                assert!(!device(&devices, "3-1").available);
                assert!(device(&devices, "3-2").available);
                assert!(matches!(
                    host.bind_commissioning(&published),
                    Err(RuntimeError::Busy)
                ));
                host.close_commissioning().unwrap();
                assert!(
                    host.inventory_commissioning(Some(saved))
                        .unwrap()
                        .iter()
                        .all(|entry| entry.available)
                );
            }
            assert!(host.fixture_stop(20));
        }
    }

    pub(crate) fn fixture_commissioning_respects_pending_maintenance_clear(
        &mut self,
        port: ResourceId,
    ) {
        let saved = self
            .runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(port)
            .unwrap()
            .clone();
        let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
        assert_eq!(
            self.suspend_setup_port(session, &saved),
            Err(RuntimeError::Rejected)
        );
        assert!(self.suspended_setup_port.is_none());
    }
}

impl Host {
    pub(crate) fn fixture_commissioning_serial_claims(device: &str) {
        let physical = "/dev/ttyUSB127";
        assert_eq!(
            commissioning_sa818::serial_identity(device),
            commissioning_sa818::serial_identity(physical)
        );
        assert!(
            commissioning_sa818::devices()
                .iter()
                .any(|entry| entry == device)
        );

        let _serial = fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for (label, enabled, serial, rig) in [
            ("disabled station serial", false, Some(physical), None),
            ("enabled station serial", true, Some(physical), None),
            ("enabled station CAT", true, None, Some(physical)),
        ] {
            let driver = Driver::default();
            let mut sections = vec![(
                station::LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            )];
            if let Some(path) = serial {
                sections[0].3["serial"] = json!({"device":path});
            }
            if let Some(path) = rig {
                sections.push((
                    station::LOCAL,
                    ResourceKind::Control,
                    "",
                    json!({"enabled":false,"backend":"hamlib","hamlib":{
                        "model":"RIG_MODEL_IC7300","device":path
                    }}),
                ));
            }
            let config = station::prepare(
                &[(station::LOCAL, "radio", json!({"enabled":enabled}))],
                &sections,
            );
            let saved = config
                .runtime()
                .radio
                .port(station::LOCAL.parse().unwrap())
                .unwrap()
                .clone();
            // SAFETY: the fixture services remain live through host shutdown.
            let services = unsafe { HostServices::open(descriptor(&driver)) }.unwrap();
            let mut host =
                Host::fixture_start(config, media(), services, Instant::now(), clock()).unwrap();
            let includes_alias = |host: &Host| {
                host.unassigned_sa818_devices()
                    .unwrap()
                    .iter()
                    .any(|entry| entry == device)
            };
            assert_eq!(includes_alias(&host), !enabled, "{label}");

            if enabled {
                let revision = host.radio_preparation.revision.clone().unwrap();
                let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
                host.open_commissioning(
                    session,
                    bound(&driver),
                    Settings::default(),
                    saved,
                    revision,
                )
                .unwrap();
                assert_eq!(includes_alias(&host), serial.is_some(), "{label}");
                host.close_commissioning().unwrap();
                assert!(!includes_alias(&host), "{label}");
            }
            assert!(host.fixture_stop(20));
        }
    }
}

#[test]
fn commissioning_native_finish_reports_failed_mixer_restoration_and_recovers_incumbent() {
    use crate::lifecycle::tests::{fixture_engine, fixture_stop};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        mixer: Mutex::new(Some(650)),
        ..Driver::default()
    };
    let config = configuration(&driver);
    let saved = station::LOCAL.parse().unwrap();
    let baseline = config.runtime().radio.port(saved).unwrap().clone();
    // SAFETY: the fixture driver and its callbacks stay live until fixture_stop.
    let engine =
        unsafe { fixture_engine(config, descriptor(&driver), fixture::control_descriptor()) }
            .unwrap();
    let revision = engine
        .run(|host| Ok(host.radio_preparation.revision.clone().unwrap()))
        .unwrap();
    let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    engine
        .commissioning_open_native(
            session,
            bound(&driver),
            Settings::default(),
            baseline.clone(),
            revision,
        )
        .unwrap();
    let settings = Settings {
        capture_gain: Some(360),
        ..Settings::default()
    };
    engine
        .commissioning_input_native(session, Input::Settings(settings), Some(baseline.clone()))
        .unwrap();
    assert_eq!(*driver.mixer.lock().unwrap(), Some(360));

    driver.mixer_refused.store(true, Ordering::Release);
    assert!(matches!(
        engine.commissioning_finish_native(session),
        Err(RuntimeError::Busy)
    ));
    engine
        .run(|host| {
            let owner = host.commissioning.as_mut().unwrap();
            // Advance only the fixture retirement clock after observing a real refused mixer operation.
            let started = owner.close_started.unwrap();
            owner.close_started = started.checked_sub(Duration::from_millis(251));
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        engine.commissioning_finish_native(session),
        Err(RuntimeError::Preparation)
    ));
    assert!(matches!(
        engine.commissioning_finish_native(session),
        Err(RuntimeError::MissingNode)
    ));
    assert_eq!(*driver.mixer.lock().unwrap(), Some(360));
    engine
        .run(move |host| {
            assert!(host.commissioning.is_none());
            assert!(host.suspended_setup_port.is_none());
            let lease = &host
                .leases
                .iter()
                .find(|(name, _)| name == station::LOCAL)
                .unwrap()
                .1;
            assert!(lease.lock().unwrap().worker.is_some());
            assert_eq!(
                host.runtime
                    .modular_configuration()
                    .unwrap()
                    .radio
                    .port(saved),
                Some(&baseline)
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(fixture_stop(), 0);
}

#[test]
fn commissioning_native_requires_both_noise_levels_and_rejects_clipped_qualified_receive() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    for (raw, software, classification) in [
        (0.25, Some(0.0), Some(ReceiverNoise::Silence)),
        (0.0, Some(0.25), Some(ReceiverNoise::Broadband)),
        (0.25, Some(2.2), Some(ReceiverNoise::Broadband)),
        (0.25, None, None),
    ] {
        *driver.meters.lock().unwrap() = Some(Meters {
            input_peak: raw,
            ..Meters::default()
        });
        send(&mut host, Input::Measure(Measurement::Noise));
        driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
        driver.feed(false, [0.0; 480]);
        if let Some(software) = software {
            let mut seed = 7_u32;
            for _ in 0..200 {
                let block = std::array::from_fn(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (((seed >> 8) as f32 / 16_777_216.0 - 0.5) * software).clamp(-1.0, 1.0)
                });
                driver.feed(true, block);
            }
        } else {
            driver.advance_pcm_clock(&mut host, receive_check_window(Measurement::Noise) + 1);
            driver.feed(false, [0.0; 480]);
        }
        let measured = send(&mut host, Input::Keepalive);
        assert_eq!(
            measured.result.unwrap().state,
            MeasurementState::NeedsVerification
        );
        assert_eq!(measured.observations.receiver_noise, classification);
        assert_eq!(measured.observations.raw_peak_dbfs.is_some(), raw > 0.0);
        if software == Some(0.0) {
            assert!(measured.observations.deemphasized_peak_dbfs.is_none());
        }
        // Later keyed noise does not overwrite the measurement already presented.
        if software.is_some() {
            driver.feed(true, [0.001; 480]);
            let later = send(&mut host, Input::Keepalive);
            assert_eq!(
                later.observations.deemphasized_peak_dbfs,
                measured.observations.deemphasized_peak_dbfs
            );
        }
    }

    send(&mut host, Input::Measure(Measurement::Receive));
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    for (qualified, clipped) in [(false, false), (true, true), (false, false)] {
        *driver.meters.lock().unwrap() = Some(Meters {
            carrier: qualified,
            qualified,
            clipped,
            input_peak: if clipped { 1.0 } else { 0.25 },
            output_peak: 0.25,
            ..Meters::default()
        });
        driver.feed(qualified, [0.1; 480]);
        let read = send(&mut host, Input::Keepalive);
        assert_eq!(read.result.unwrap().state, MeasurementState::Running);
    }
    driver.advance_pcm_clock(&mut host, receive_check_window(Measurement::Receive) + 1);
    driver.feed(false, [0.0; 480]);
    let rejected = send(&mut host, Input::Keepalive);
    assert_eq!(
        rejected.result.unwrap().state,
        MeasurementState::NeedsVerification
    );
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_rejects_a_complete_wrong_dtmf_sequence_without_tuning_gain() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    let initial = send(&mut host, Input::Measure(Measurement::Dtmf));
    driver.feed(false, [0.0; 480]);
    driver.feed(false, [0.0; 480]);
    for (low, high) in [
        (697.0, 1209.0),
        (697.0, 1633.0),
        (941.0, 1633.0),
        (941.0, 1477.0),
    ] {
        driver.digit(low, high);
    }
    driver.feed(false, [0.0; 480]);
    driver.advance_pcm_clock(&mut host, DTMF_IDLE_SETTLE_MS + 1);
    driver.feed(false, [0.0; 480]);
    let rejected = send(&mut host, Input::Keepalive);
    assert_eq!(rejected.result.as_ref().unwrap().received.concat(), "1AD#");
    assert_eq!(
        rejected.result.unwrap().state,
        MeasurementState::NeedsVerification
    );
    assert_eq!(
        rejected.settings.dtmf_gain_db,
        initial.settings.dtmf_gain_db
    );
    assert_eq!(rejected.settings.deemphasis, initial.settings.deemphasis);

    driver.digit(941.0, 1209.0);
    let repeated = send(&mut host, Input::Keepalive);
    assert_eq!(repeated.result.as_ref().unwrap().received.concat(), "1AD#");
    assert_eq!(
        repeated.result.unwrap().state,
        MeasurementState::NeedsVerification
    );
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_rejects_clipped_short_and_full_dtmf_checks() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        input_peak: 0.25,
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    for kind in [Measurement::Dtmf, Measurement::DtmfFull] {
        meters.clipped = false;
        *driver.meters.lock().unwrap() = Some(meters);
        let initial = send(&mut host, Input::Measure(kind));
        driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
        driver.feed(false, [0.0; 480]);
        send(&mut host, Input::Keepalive);
        let sequence = if kind == Measurement::Dtmf {
            for (low, high) in [
                (697.0, 1209.0),
                (697.0, 1633.0),
                (941.0, 1633.0),
                (941.0, 1209.0),
            ] {
                driver.digit(low, high);
            }
            "1AD*"
        } else {
            for low in [697.0, 770.0, 852.0, 941.0] {
                for high in [1209.0, 1336.0, 1477.0, 1633.0] {
                    driver.digit(low, high);
                    send(&mut host, Input::Keepalive);
                }
            }
            "123A456B789C*0#D"
        };
        meters.clipped = true;
        *driver.meters.lock().unwrap() = Some(meters);
        driver.feed(false, [0.0; 480]);
        send(&mut host, Input::Keepalive);
        driver.advance_pcm_clock(&mut host, DTMF_IDLE_SETTLE_MS + 1);
        driver.feed(false, [0.0; 480]);
        let result = send(&mut host, Input::Keepalive);
        assert_eq!(result.settings, initial.settings);
        let status = result.result.unwrap();
        assert_eq!(status.received.concat(), sequence);
        assert_eq!(result.observations.adc_clipped, Some(true));
        assert_eq!(
            status.state,
            if kind == Measurement::Dtmf {
                MeasurementState::NeedsVerification
            } else {
                MeasurementState::Running
            }
        );
    }
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_retires_an_expired_dtmf_probe_after_a_restore_refusal() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        ..Driver::default()
    };
    let (mut host, session, baseline) = begin(&driver);
    let mut profile = baseline.clone();
    let mut settings = Settings::default();
    settings.set_tone_families(ToneFamily::Ctcss, ToneFamily::None);
    profile.settings.signals.rx.ctcss.enabled = true;
    profile.settings.signals.rx.ctcss.binding.source = SignalSource::Dsp;
    host.input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    let running = host
        .input_commissioning(session, Input::Measure(Measurement::Dtmf), None)
        .unwrap();
    assert_eq!(running.result.unwrap().state, MeasurementState::Running);
    assert_eq!(
        host.input_commissioning(session, Input::Keepalive, None)
            .unwrap()
            .result
            .unwrap()
            .state,
        MeasurementState::Running
    );
    assert!(host.commissioning.as_ref().unwrap().temporary);
    let stages = driver.staged.load(Ordering::Acquire);
    *driver.stage_replies.lock().unwrap() = VecDeque::from([-1]);
    driver.advance_pcm_clock(&mut host, receive_check_window(Measurement::Dtmf) + 1);
    assert!(matches!(
        host.input_commissioning(session, Input::Keepalive, None),
        Err(RuntimeError::MissingNode)
    ));
    assert_eq!(driver.staged.load(Ordering::Acquire), stages + 1);
    let owner = host.commissioning.as_ref().unwrap();
    assert!(owner.closing);
    assert_eq!(render(&host), (0, 0, false));
    host.maintain_commissioning();
    assert!(host.commissioning.is_none());
    assert!(host.suspended_setup_port.is_none());
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(baseline.id),
        Some(&baseline)
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_requires_cos_verification_again_after_explicit_pin_changes() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut meters = Meters {
        input_peak: 0.25,
        ..Meters::default()
    };
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(meters)),
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    let initial = Settings {
        cos_source: CosSource::Hardware,
        ..Settings::default()
    };
    profile.settings.signals.rx.squelch.binding.source = SignalSource::SoundChipGpio;
    host.input_commissioning(session, Input::Settings(initial), Some(profile))
        .unwrap();
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    let mut prove = |host: &mut Host| {
        send(host, Input::Measure(Measurement::Cos));
        driver.advance_pcm_clock(host, FRESH_MS + 1);
        for carrier in [false, true, false] {
            meters.carrier = carrier;
            *driver.meters.lock().unwrap() = Some(meters);
            driver.feed(carrier, [0.0; 480]);
            send(host, Input::Keepalive);
        }
        send(host, Input::Keepalive)
    };
    let verified = prove(&mut host);
    assert!(verified.observations.hardware_cos_verified);
    assert_eq!(verified.observations.hardware_cos_inverted, Some(false));

    let settings = Settings {
        cos_pin: Some("3".into()),
        ..verified.settings
    };
    let mut profile = host.commissioning.as_ref().unwrap().profile.clone();
    profile.settings.signals.rx.squelch.binding.pins = vec![3];
    let edited = host
        .input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    assert_eq!(edited.settings.cos_pin.as_deref(), Some("3"));
    assert!(!edited.observations.hardware_cos_verified);
    assert_eq!(edited.observations.hardware_cos_inverted, None);
    assert!(edited.result.is_none());

    let rechecked = prove(&mut host);
    assert!(rechecked.observations.hardware_cos_verified);
    assert_eq!(rechecked.settings.cos_pin.as_deref(), Some("3"));
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_rejects_another_draft_owner_and_different_hardware() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver::default();
    let config = configuration(&driver);
    let saved = station::LOCAL.parse().unwrap();
    let baseline = config.runtime().radio.port(saved).unwrap().clone();
    // SAFETY: the provider callbacks retain the driver until the fixture's shutdown.
    let services = unsafe { HostServices::open(descriptor(&driver)) }.unwrap();
    let mut host = Host::fixture_start(config, media(), services, Instant::now(), clock()).unwrap();
    let revision = host.radio_preparation.revision.clone().unwrap();
    let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    let alternate = station::SECOND_LOCAL.parse().unwrap();

    let mut wrong = bound(&driver);
    wrong.selected.device_identifier = "another-device".into();
    assert!(matches!(
        host.open_commissioning(
            session,
            wrong,
            Settings::default(),
            baseline.clone(),
            revision.clone()
        ),
        Err(RuntimeError::Rejected)
    ));
    assert!(host.commissioning.is_none());
    assert!(host.suspended_setup_port.is_none());
    host.open_commissioning(
        session,
        bound(&driver),
        Settings::default(),
        baseline.clone(),
        revision.clone(),
    )
    .unwrap();
    assert!(matches!(
        host.open_commissioning(
            alternate,
            bound(&driver),
            Settings::default(),
            baseline.clone(),
            revision
        ),
        Err(RuntimeError::Busy)
    ));
    assert_eq!(host.commissioning.as_ref().unwrap().id, session);
    host.close_commissioning().unwrap();
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(saved),
        Some(&baseline)
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_preserves_receive_filter_when_dtmf_tilt_is_ambiguous() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    let original = send(&mut host, Input::Measure(Measurement::Dtmf));
    driver.feed(false, [0.0; 480]);
    for (low, high) in [
        (697.0_f32, 1209.0_f32),
        (697.0, 1633.0),
        (941.0, 1633.0),
        (941.0, 1209.0),
    ] {
        // The raw keypad has half the frequency tilt that would justify de-emphasis.
        let scale = |frequency: f32| 0.08 * (frequency / 1000.0).sqrt();
        for frame in 0..12 {
            let pcm = std::array::from_fn(|index| {
                let phase = (frame * 480 + index) as f32 * std::f32::consts::TAU / 48_000.0;
                scale(low) * (low * phase).sin() + scale(high) * (high * phase).sin()
            });
            driver.feed(true, pcm);
        }
        for _ in 0..10 {
            driver.feed(true, [0.0; 480]);
        }
        send(&mut host, Input::Keepalive);
    }
    driver.feed(false, [0.0; 480]);
    driver.advance_pcm_clock(&mut host, DTMF_IDLE_SETTLE_MS + 1);
    driver.feed(false, [0.0; 480]);
    let fitted = send(&mut host, Input::Keepalive);
    assert_eq!(fitted.result.as_ref().unwrap().received.concat(), "1AD*");
    assert_eq!(fitted.result.unwrap().state, MeasurementState::Passed);
    assert_eq!(fitted.settings.deemphasis, original.settings.deemphasis);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_excludes_nonfinite_or_missing_receiver_meters() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: f32::NAN,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    send(&mut host, Input::Measure(Measurement::Noise));
    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    driver.feed(false, [0.0; 480]);
    for _ in 0..200 {
        driver.feed(true, [f32::NAN; 480]);
    }
    let invalid = send(&mut host, Input::Keepalive);
    assert_eq!(
        invalid.result.unwrap().state,
        MeasurementState::NeedsVerification
    );
    assert!(invalid.observations.raw_peak_dbfs.is_none());
    assert!(invalid.observations.deemphasized_peak_dbfs.is_none());
    assert!(invalid.observations.receiver_noise.is_none());

    *driver.meters.lock().unwrap() = None;
    send(&mut host, Input::Measure(Measurement::Noise));
    driver.advance_pcm_clock(&mut host, receive_check_window(Measurement::Noise) + 1);
    driver.feed(false, [0.0; 480]);
    let missing = send(&mut host, Input::Keepalive);
    assert_eq!(
        missing.result.unwrap().state,
        MeasurementState::NeedsVerification
    );
    assert!(missing.observations.raw_peak_dbfs.is_none());
    assert!(missing.observations.receiver_noise.is_none());
    assert_eq!(missing.observations.adc_clipped, None);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_fences_uart_while_keyed_or_stale_and_rf_without_actuator() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    let missing = "/dev/rpt-fixture-missing-uart";
    provider_idle(&host);
    host.input_commissioning(session, Input::Test(TestSignal::Carrier), None)
        .unwrap();
    assert_eq!(render(&host), (1, 0, false));
    assert!(matches!(
        Engine::check_sa818(&mut host, session, missing),
        Err(RuntimeError::Busy)
    ));
    host.input_commissioning(session, Input::Stop, None)
        .unwrap();
    provider_idle(&host);
    assert!(matches!(
        Engine::check_sa818(&mut host, session, missing),
        Err(RuntimeError::Unavailable)
    ));

    driver.advance_pcm_clock(&mut host, FRESH_MS + 1);
    assert!(matches!(
        Engine::check_sa818(&mut host, session, missing),
        Err(RuntimeError::Busy)
    ));
    assert_eq!(render(&host), (0, 0, false));

    let settings = Settings {
        name: "No PTT actuator".into(),
        ..Settings::default()
    };
    profile.settings.signals.tx.ptt.source = SignalSource::NoActuator;
    host.input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    provider_idle(&host);
    for offered in [TestSignal::Carrier, TestSignal::Reference] {
        assert!(matches!(
            host.input_commissioning(session, Input::Test(offered), None),
            Err(RuntimeError::Unavailable)
        ));
        assert_eq!(render(&host), (0, 0, false));
    }
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_voice_extends_past_thirty_seconds_until_gain_converges() {
    use MeasurementPrompt::{ConfirmVoice, RecordVoice, UnkeyRadio};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    let baseline = send(&mut host, Input::Measure(Measurement::Voice))
        .settings
        .rx_gain_db;
    driver.feed(false, [0.0; 480]);
    let talk = |amplitude: f32| {
        let block = std::array::from_fn(|index| {
            amplitude * (std::f32::consts::TAU * index as f32 / 48.0).sin()
        });
        for _ in 0..300 {
            driver.feed(true, block);
        }
    };
    for _ in 0..9 {
        driver.advance_pcm_clock(&mut host, 3_000);
        talk(0.1);
        let reading = send(&mut host, Input::Keepalive);
        assert_eq!(reading.result.unwrap().prompt, Some(ConfirmVoice));
    }
    driver.advance_pcm_clock(&mut host, 3_000);
    talk(0.022);
    let unsettled = send(&mut host, Input::Keepalive);
    assert_eq!(unsettled.result.unwrap().prompt, Some(RecordVoice));
    assert_eq!(unsettled.settings.rx_gain_db, baseline);
    let gain = host
        .commissioning
        .as_ref()
        .unwrap()
        .measurement
        .as_ref()
        .unwrap()
        .voice
        .trial_gain
        .unwrap();
    driver.advance_pcm_clock(&mut host, 3_000);
    talk(0.1 * 10_f32.powf((gain - baseline) as f32 / 20.0));
    let ready = send(&mut host, Input::Keepalive);
    assert_eq!(ready.result.unwrap().prompt, Some(UnkeyRadio));
    assert_eq!(ready.settings.rx_gain_db, baseline);
    for _ in 0..50 {
        driver.feed(true, [0.0; 480]);
    }
    driver.feed(false, [0.0; 480]);
    let released = send(&mut host, Input::Keepalive);
    assert_eq!(released.result.unwrap().state, MeasurementState::Passed);
    assert_eq!(released.settings.rx_gain_db, gain);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_voice_restores_confirmed_or_original_gain_on_trial_release() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    for (amplitude, windows, expected) in [
        (0.06, 2, MeasurementState::Passed),
        (0.025, 1, MeasurementState::NeedsVerification),
    ] {
        let baseline = send(&mut host, Input::Measure(Measurement::Voice))
            .settings
            .rx_gain_db;
        driver.feed(false, [0.0; 480]);
        let block =
            std::array::from_fn(|i| amplitude * (std::f32::consts::TAU * i as f32 / 48.0).sin());
        for _ in 0..windows {
            for _ in 0..300 {
                driver.feed(true, block);
            }
            send(&mut host, Input::Keepalive);
        }
        let owner = host.commissioning.as_ref().unwrap();
        assert!(owner.temporary);
        assert!(
            owner
                .measurement
                .as_ref()
                .unwrap()
                .voice
                .trial_gain
                .is_some()
        );
        driver.feed(false, [0.0; 480]);
        let released = send(&mut host, Input::Keepalive);
        assert_eq!(released.result.unwrap().state, expected);
        assert_eq!(released.settings.rx_gain_db, baseline);
        assert!(!host.commissioning.as_ref().unwrap().temporary);
    }
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_retains_release_and_invalidating_tail_queued_during_gain_activation() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let send = |host: &mut Host, input| host.input_commissioning(session, input, None).unwrap();
    let block = std::array::from_fn(|i| 0.06 * (std::f32::consts::TAU * i as f32 / 48.0).sin());
    for (tail, expected) in [
        (0.0, MeasurementState::Passed),
        (0.95, MeasurementState::NeedsVerification),
    ] {
        let baseline = send(&mut host, Input::Measure(Measurement::Voice))
            .settings
            .rx_gain_db;
        driver.feed(false, [0.0; 480]);
        for _ in 0..300 {
            driver.feed(true, block);
        }
        assert_eq!(
            send(&mut host, Input::Keepalive).result.unwrap().prompt,
            Some(MeasurementPrompt::ConfirmVoice)
        );
        *driver.release_during_stage.lock().unwrap() = Some(tail);
        for _ in 0..300 {
            driver.feed(true, block);
        }
        send(&mut host, Input::Keepalive);
        // The new epoch is keyed again. Its PCM cannot reopen the prior talk.
        for _ in 0..300 {
            driver.feed(true, block);
        }
        let released = send(&mut host, Input::Keepalive);
        assert_eq!(released.result.unwrap().state, expected);
        assert_eq!(released.settings.rx_gain_db, baseline);
    }
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_accepts_usable_voice_at_maximum_gain_without_restaging() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        manual_pcm: true,
        meters: Mutex::new(Some(Meters {
            input_peak: 0.25,
            ..Meters::default()
        })),
        ..Driver::default()
    };
    let (mut host, session, mut profile) = begin(&driver);
    let settings = Settings {
        rx_gain_db: 30.0,
        ..Settings::default()
    };
    profile.settings.rx_audio.input_gain_db = settings.rx_gain_db;
    host.input_commissioning(session, Input::Settings(settings), Some(profile))
        .unwrap();
    host.input_commissioning(session, Input::Measure(Measurement::Voice), None)
        .unwrap();
    let stages = driver.staged.load(Ordering::Acquire);
    let speech =
        std::array::from_fn(|index| 0.06 * (std::f32::consts::TAU * index as f32 / 48.0).sin());
    driver.feed(false, [0.0; 480]);
    for _ in 0..320 {
        driver.feed(true, speech);
    }
    driver.feed(false, [0.0; 480]);
    let measured = host
        .input_commissioning(session, Input::Keepalive, None)
        .unwrap();
    let lufs = measured.observations.voice_lufs.unwrap();
    assert!((-29.0..-23.0).contains(&lufs), "{lufs}");
    assert_eq!(measured.result.unwrap().state, MeasurementState::Passed);
    assert_eq!(measured.settings.rx_gain_db, 30.0);
    assert_eq!(driver.staged.load(Ordering::Acquire), stages);
    host.close_commissioning().unwrap();
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_clears_a_live_dac_override_to_the_exact_captured_floor() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        outputs: Mutex::new(Some([5, 620])),
        ..Driver::default()
    };
    let (mut host, session, _) = begin(&driver);
    let owner = host.commissioning.as_mut().unwrap();
    let below_floor = json!({"tx_a_gain":15}).as_object().unwrap().clone();
    assert!(owner.settings.update(below_floor).is_err());
    assert_eq!(owner.apply_mixer(1, Some(15)), Err(RuntimeError::Rejected));
    assert_eq!(*driver.outputs.lock().unwrap(), Some([16, 620]));
    provider_idle(&host);
    let running = host
        .input_commissioning(session, Input::Test(TestSignal::Signaling), None)
        .unwrap();
    let stages = driver.staged.load(Ordering::Acquire);
    let edited = running
        .settings
        .update(json!({"tx_a_gain":250}).as_object().unwrap().clone())
        .unwrap();
    let raised = host
        .input_commissioning(session, Input::Settings(edited), None)
        .unwrap();
    assert_eq!(*driver.outputs.lock().unwrap(), Some([250, 620]));
    assert_eq!(render(&host), (1, 1, true));

    let released = raised
        .settings
        .update(json!({"tx_a_gain":null}).as_object().unwrap().clone())
        .unwrap();
    let readback = host
        .input_commissioning(session, Input::Settings(released), None)
        .unwrap();
    assert_eq!(readback.settings.tx_a_gain, None);
    assert_eq!(readback.settings.tx_b_gain, Some(620));
    assert_eq!(*driver.outputs.lock().unwrap(), Some([5, 620]));
    assert_eq!(driver.staged.load(Ordering::Acquire), stages);
    assert_eq!(render(&host), (1, 1, true));
    host.close_commissioning().unwrap();
    assert_eq!(*driver.outputs.lock().unwrap(), Some([5, 620]));
    assert!(host.fixture_stop(20));
}

#[test]
fn commissioning_native_finishes_a_new_mono_port_with_only_its_available_mixer() {
    use crate::lifecycle::tests::{fixture_engine, fixture_stop};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let driver = Driver {
        mixer: Mutex::new(Some(650)),
        ..Driver::default()
    };
    let session = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    let proposed = configuration(&driver);
    let mut profile = proposed
        .runtime()
        .radio
        .port(station::LOCAL.parse().unwrap())
        .unwrap()
        .clone();
    profile.id = session;
    profile.settings.interface.audio.output_device_channels = 1;
    let mut selected = bound(&driver).selected;
    selected.audio.as_mut().unwrap().playback_channels = 1;
    let new_mono = hardware(selected, true, None);
    // SAFETY: the fixture callbacks and driver stay live through fixture_stop.
    let engine = unsafe {
        fixture_engine(
            station::prepare(&[], &[]),
            descriptor(&driver),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let revision = engine
        .run(|host| Ok(host.radio_preparation.revision.clone().unwrap()))
        .unwrap();
    let initial = engine
        .commissioning_open_native(
            session,
            new_mono,
            Settings::default(),
            profile.clone(),
            revision,
        )
        .unwrap();
    let edited = initial
        .settings
        .update(json!({"capture_gain":360}).as_object().unwrap().clone())
        .unwrap();
    engine
        .commissioning_input_native(session, Input::Settings(edited), Some(profile))
        .unwrap();
    assert_eq!(*driver.mixer.lock().unwrap(), Some(360));
    let finished = engine.commissioning_finish_native(session).unwrap();
    assert_eq!(*driver.mixer.lock().unwrap(), Some(650));
    let audio = finished.interface["audio"].as_object().unwrap();
    assert_eq!(audio["output_device_channels"], 1);
    assert_eq!(
        audio["input_gain_db"],
        json!(20.0 * (360.0_f64 / 500.0).log10())
    );
    assert!(!audio.contains_key("output_a_gain_db"));
    assert!(!audio.contains_key("output_b_gain_db"));
    assert_eq!(fixture_stop(), 0);
}

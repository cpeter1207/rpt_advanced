//! Exercise the actual mTLS admission, HAL coordinator, durable edit guard and owner handoff.
use super::*;
use crate::commissioning as commissioning_fixture;
#[path = "../../../../peer-support/tests/support/https_frontend.rs"]
mod frontend;
mod review;
use crate::management::{
    Adoption, AdoptionOutcome, Coordinator, Effect, Fault, Observed, OperationOwner,
    PreparedConfiguration, Runtime,
};
use rpt_advanced_core::command_language::Invocation;
use rptadv_peer_support::https::{
    CertificateDer, Listener, OriginPolicy, PrivateKeyDer, ServerIdentity, ServiceId, ServiceTrust,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const FIXTURE_SA818_DEVICE: &str = "/dev/ttyUSB9";
const FIXTURE_OTHER_SA818_DEVICE: &str = "/dev/ttyUSB10";
const FIXTURE_AUXILIARY_INTERFACE: &str = "fixture-auxiliary";

#[derive(PartialEq, Eq)]
enum WorkingEditPoint {
    AfterPrepare,
    AfterDesiredRename,
    BeforeFinalInspection,
}

enum OperationTransition {
    Adopt(String),
    StopGeneration,
}

#[test]
fn commissioning_is_unavailable_for_a_runtime_without_hardware() {
    use crate::{
        commissioning_sa818::{Bandwidth, Channel},
        fixture::station,
    };
    use rpt_advanced_core::{
        command_language::PreparedAction, config::resources::candidate::ResourceKind,
    };
    use std::convert::Infallible;

    struct Unavailable;
    impl Runtime for Unavailable {
        type Prepared = Infallible;

        fn permits_save(&self, _: &str) -> bool {
            false
        }

        fn prepare(&self, _: &PreparedConfiguration, _: &str) -> Result<Self::Prepared, Fault> {
            Err(Fault::Unavailable)
        }

        fn adopt(&self, prepared: Self::Prepared) -> Adoption {
            match prepared {}
        }

        fn prepare_credentials(
            &self,
            _: &mut Self::Prepared,
            _: &crate::configuration_private::Credentials,
        ) -> Result<(), Fault> {
            Err(Fault::Unavailable)
        }

        fn inhibit_uncertain(&self, _: Option<&str>, _: Fault) {}

        fn diagnostic(&self, _: crate::management::Diagnostic) {}

        fn observed(&self) -> Observed {
            Observed::default()
        }

        fn operation_owner(
            &self,
            _: ResourceId,
            _: &str,
            _: &PreparedAction,
        ) -> Result<OperationOwner, Fault> {
            Err(Fault::Unavailable)
        }

        fn dispatch(&self, _: &str, _: Invocation) -> Effect {
            Effect::Rejected
        }
    }

    let runtime = Unavailable;
    let port = station::LOCAL.parse().unwrap();
    let prepared = station::prepare(
        &[(station::LOCAL, "radio", json!({}))],
        &[(
            station::LOCAL,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    let profile = prepared.runtime().radio.port(port).unwrap();
    let hardware = RuntimeFixture::commissioning_hardware();
    let settings = commissioning_fixture::Settings::default();
    let selection = commissioning_fixture::Selection::Existing {
        existing_port: port,
    };
    let channel = Channel {
        device: FIXTURE_SA818_DEVICE.into(),
        rx_hz: 446_100_000,
        offset_hz: 0,
        bandwidth: Bandwidth::Wide,
        squelch: 4,
        rx_tone: "0000".into(),
        tx_tone: "0000".into(),
    };
    assert!(!runtime.supports_commissioning());
    assert!(runtime.commissioning_sa818_devices().is_empty());
    assert_eq!(
        runtime.commissioning_inventory().err(),
        Some(Fault::Unavailable)
    );
    assert_eq!(
        runtime.commissioning_bind(&selection).err(),
        Some(Fault::Unavailable)
    );
    assert_eq!(
        runtime
            .commissioning_open(port, &hardware, &settings, "fixture-revision", profile)
            .err(),
        Some(Fault::Unavailable)
    );
    assert_eq!(
        runtime.commissioning_snapshot(port).err(),
        Some(Fault::Unavailable)
    );
    assert_eq!(
        runtime
            .commissioning_read_sa818(port, &channel.device)
            .err(),
        Some(Fault::Unavailable)
    );
    assert_eq!(
        runtime.commissioning_program_sa818(port, &channel).err(),
        Some(Fault::Unavailable)
    );
    let unapproved = Channel {
        device: "/tmp/not-a-serial-device".into(),
        ..channel
    };
    assert_eq!(
        runtime.commissioning_retune_sa818(&unapproved),
        Err(Fault::Conflict)
    );
    assert_eq!(
        runtime
            .commissioning_input(port, commissioning_fixture::Input::Stop, None)
            .err(),
        Some(Fault::Unavailable)
    );
    assert_eq!(
        runtime.commissioning_finish(port).err(),
        Some(Fault::Unavailable)
    );
    assert_eq!(runtime.commissioning_close(port), Err(Fault::Unavailable));
}

#[derive(Default)]
pub(crate) struct RuntimeFixture {
    commissioning_enabled: AtomicBool,
    commissioning_claimed: AtomicBool,
    commissioning_external_carrier: AtomicBool,
    commissioning_reopen_radioless: AtomicBool,
    commissioning_fail_stage_identity: AtomicBool,
    commissioning_storage_unavailable: AtomicBool,
    commissioning_close_refused: AtomicBool,
    commissioning_revision_drift: Mutex<Option<(std::path::PathBuf, StatePointer)>>,
    inhibit_after_save_admission: AtomicBool,
    commissioning_sa818_unavailable: AtomicBool,
    commissioning_sa818_offset_hz: AtomicI32,
    commissioning_reject_settings: AtomicBool,
    commissioning_sa818_retunes: Mutex<Vec<crate::commissioning_sa818::Channel>>,
    commissioning_sa818_retune_errors: Mutex<std::collections::VecDeque<Fault>>,
    commissioning_measurements: Mutex<Vec<(commissioning_fixture::Measurement, bool)>>,
    commissioning: Mutex<
        Option<(
            ResourceId,
            commissioning_fixture::PortHardware,
            commissioning_fixture::Reading,
        )>,
    >,
    validate_message_uploads: AtomicBool,
    speech_uploads_unavailable: AtomicBool,
    speech_verification_pause: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    preview_enabled: AtomicBool,
    preview_restore_busy: AtomicBool,
    saves_inhibited: AtomicBool,
    preview_updates: Mutex<Vec<bool>>,
    preview_transmit: Mutex<Option<(bool, bool)>>,
    hold: AtomicBool,
    resume_preparation: Mutex<Option<mpsc::Receiver<()>>>,
    report_slow_save: Mutex<Option<mpsc::Sender<&'static str>>>,
    status_projection_arrival: Mutex<Option<mpsc::Sender<()>>>,
    status_projection_disconnect_arrival: Mutex<Option<mpsc::Sender<()>>>,
    status_projection_after: AtomicBool,
    voice_request_arrival: Mutex<Option<mpsc::Sender<()>>>,
    voice_committed_arrival: Mutex<Option<mpsc::Sender<()>>>,
    voice_request_after_verification: AtomicBool,
    contend: Mutex<Option<std::path::PathBuf>>,
    release_competitor: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    fail_admission: AtomicBool,
    rollback: AtomicBool,
    remove_key: AtomicBool,
    damage_working: Mutex<Option<std::path::PathBuf>>,
    late_working_edit: Mutex<Option<(WorkingEditPoint, std::path::PathBuf)>>,
    fail_selector: AtomicBool,
    confirm_before_recovery: Mutex<Option<std::path::PathBuf>>,
    prepared_credentials: std::sync::atomic::AtomicUsize,
    final_inspections: std::sync::atomic::AtomicUsize,
    adoptions: std::sync::atomic::AtomicUsize,
    prepared_domain: Mutex<
        std::sync::Weak<rpt_advanced_core::config::resources::generation::RuntimeConfiguration>,
    >,
    inhibit_history: Mutex<Vec<(Option<String>, Fault)>>,
    inhibits: std::sync::atomic::AtomicUsize,
    warnings: std::sync::atomic::AtomicUsize,
    transport_events: Mutex<Vec<rptadv_peer_support::https::TransportEvent>>,
    private_setting_warnings: std::sync::atomic::AtomicUsize,
    recording_cleanup_warning: AtomicBool,
    resource_warnings:
        Mutex<Vec<rpt_advanced_core::config::resources::candidate::CandidateWarning>>,

    terminal: Mutex<Option<(String, std::sync::mpsc::SyncSender<AdoptionOutcome>)>>,
    maintenance_ports: Mutex<BTreeMap<ResourceId, Arc<rpt_advanced_core::runtime::GenerationWork>>>,
    maintenance_replacement:
        Mutex<Option<(ResourceId, Arc<rpt_advanced_core::runtime::GenerationWork>)>>,
    hold_dispatch: AtomicBool,
    operation_admission_delay_ms: std::sync::atomic::AtomicU64,
    maintenance_attempts: std::sync::atomic::AtomicUsize,
    operation_transition: Mutex<Option<OperationTransition>>,
    reported_operation_owner: Mutex<Option<ResourceScope>>,
    dispatch_attempts: std::sync::atomic::AtomicUsize,
    reject_credentials: AtomicBool,
    observed: Mutex<Observed>,
    voice_reads_until_unavailable: std::sync::atomic::AtomicUsize,
    domain: Mutex<
        Option<(
            rpt_advanced_core::runtime::NodeHost<(), ()>,
            rpt_advanced_core::site::SiteController,
        )>,
    >,
    dispatched: std::sync::atomic::AtomicUsize,
}

impl RuntimeFixture {
    fn commissioning_hardware() -> commissioning_fixture::PortHardware {
        use commissioning_fixture::{Capabilities, Interface, PortHardware};
        PortHardware {
            sa818_restore: None,
            selected: Interface {
                id: "fixture-radio".into(),
                label: "Fixture radio".into(),
                available: true,
                device_identifier: "hw:3,0".into(),
                serial: Some("fixture-serial".into()),
                location: None,
                audio: None,
                capabilities: Capabilities {
                    cos: true,
                    dsp_squelch: true,
                    ptt: true,
                    tx_a_gain: true,
                    tx_b_gain: true,
                    ..Default::default()
                },
                control_pins: Vec::new(),
                usb_identity: None,
                presets: Vec::new(),
                recommended_preset: None,
                selected_preset: None,
                control_note: None,
            },
            interface: serde_json::Map::from_iter([(
                "audio".into(),
                json!({
                    "backend":"alsa", "device_selection":"exact", "device_identifier":"hw:3,0",
                    "input_device_channels":1, "output_device_channels":1
                }),
            )]),
        }
    }

    fn commissioning_auxiliary_hardware() -> commissioning_fixture::PortHardware {
        let mut hardware = Self::commissioning_hardware();
        let device = "hw:4,0";
        hardware.selected.id = FIXTURE_AUXILIARY_INTERFACE.into();
        hardware.selected.label = "Auxiliary fixture radio".into();
        hardware.selected.device_identifier = device.into();
        hardware.selected.serial = Some("auxiliary-fixture-radio".into());
        hardware.selected.capabilities.cos = false;
        hardware.selected.capabilities.dsp_squelch = false;
        hardware.interface.get_mut("audio").unwrap()["device_identifier"] = json!(device);
        hardware
    }

    pub(crate) fn transport_events(&self) -> Vec<rptadv_peer_support::https::TransportEvent> {
        self.transport_events.lock().unwrap().clone()
    }

    pub(crate) fn set_save_inhibit(&self, inhibited: bool) {
        self.saves_inhibited.store(inhibited, Ordering::Release);
    }

    pub(crate) fn report_contains_inhibit(&self, revision: &str, cause: Fault) -> bool {
        self.inhibit_history
            .lock()
            .unwrap()
            .contains(&(Some(revision.to_owned()), cause))
    }

    fn install_site_owner(&self) {
        use rpt_advanced_core::runtime::{GenerationSettings, NodeHost, RuntimeGeneration};
        let generation = RuntimeGeneration::prepare(
            11,
            GenerationSettings {
                node: "fixture".into(),
                device: "fixture".into(),
                receive_maximum: 480,
                transmit_maximum: 480,
                squelch_delay_ms: 0,
                status_snapshot_interval_ms: 50,
            },
            (),
            (),
        )
        .unwrap();
        *self.domain.lock().unwrap() = Some((
            NodeHost::new(generation),
            rpt_advanced_core::site::SiteController::new(Default::default()),
        ));
    }

    fn write_late_working_edit(&self, point: WorkingEditPoint) {
        let Some((_, path)) = self
            .late_working_edit
            .lock()
            .unwrap()
            .take_if(|(at, _)| *at == point)
        else {
            return;
        };
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap()
            .write_all(
                br#"{"kind":"macro","key":"late working edit","configuration":{"actions":[]}}"#,
            )
            .unwrap();
    }

    fn confirm_pending(&self) -> String {
        let until = Instant::now() + Duration::from_secs(5);
        let (revision, terminal) = loop {
            if let Some(token) = self.terminal.lock().unwrap().take() {
                break token;
            }
            assert!(
                Instant::now() < until,
                "runtime did not request confirmation"
            );
            thread::sleep(Duration::from_millis(2));
        };
        self.hold.store(false, Ordering::Release);
        self.observed.lock().unwrap().active_revision = Some(revision.clone());
        terminal.send(AdoptionOutcome::Confirmed).unwrap();
        revision
    }
}

impl Runtime for RuntimeFixture {
    fn supports_commissioning(&self) -> bool {
        self.commissioning_enabled.load(Ordering::Acquire)
    }

    fn commissioning_inventory(&self) -> Result<Vec<commissioning_fixture::Interface>, Fault> {
        Ok(vec![
            Self::commissioning_hardware().selected,
            Self::commissioning_auxiliary_hardware().selected,
        ])
    }

    fn commissioning_bind(
        &self,
        selection: &commissioning_fixture::Selection,
    ) -> Result<commissioning_fixture::PortHardware, Fault> {
        let mut hardware = Self::commissioning_hardware();
        hardware.selected.available = !self.commissioning_claimed.load(Ordering::Acquire);
        if self.commissioning_external_carrier.load(Ordering::Acquire) {
            hardware.selected.capabilities.cos = true;
            hardware.selected.capabilities.dsp_squelch = false;
        }
        match selection {
            commissioning_fixture::Selection::Discovered {
                interface_id,
                preset: None,
            } if *interface_id == hardware.selected.id => Ok(hardware),
            commissioning_fixture::Selection::Discovered {
                interface_id,
                preset: None,
            } if interface_id == FIXTURE_AUXILIARY_INTERFACE => {
                Ok(Self::commissioning_auxiliary_hardware())
            }
            commissioning_fixture::Selection::Discovered {
                interface_id,
                preset: Some(commissioning_fixture::PresetId::AllScanRadioless),
            } if *interface_id == hardware.selected.id => {
                let selected = &mut hardware.selected;
                selected.selected_preset = Some(commissioning_fixture::PresetId::AllScanRadioless);
                selected.capabilities.dsp_squelch = false;
                selected.capabilities.ptt = false;
                selected.capabilities.cos = true;
                Ok(hardware)
            }
            commissioning_fixture::Selection::Existing { .. } => {
                if self.commissioning_reopen_radioless.load(Ordering::Acquire) {
                    hardware.selected.selected_preset =
                        Some(commissioning_fixture::PresetId::AllScanRadioless);
                }
                Ok(hardware)
            }
            _ => Err(Fault::Missing),
        }
    }

    fn commissioning_open(
        &self,
        id: ResourceId,
        hardware: &commissioning_fixture::PortHardware,
        settings: &commissioning_fixture::Settings,
        _revision: &str,
        profile: &rpt_advanced_core::config::resources::profiles::radio::RadioPortProfile,
    ) -> Result<commissioning_fixture::Reading, Fault> {
        if hardware
            .selected
            .selected_preset
            .is_some_and(commissioning_fixture::PresetId::radioless)
        {
            use rpt_advanced_core::config::resources::profiles::radio::SignalSource;
            let ptt = &profile.settings.signals.tx.ptt;
            assert_eq!(ptt.source, SignalSource::NoActuator);
            assert!(ptt.pins.is_empty());
        }
        let mut owner = self.commissioning.lock().unwrap();
        if owner.is_some() {
            return Err(Fault::Conflict);
        }
        let reading = commissioning_fixture::Reading {
            settings: settings.clone(),
            ..Default::default()
        };
        *owner = Some((id, hardware.clone(), reading.clone()));
        Ok(reading)
    }

    fn commissioning_snapshot(
        &self,
        id: ResourceId,
    ) -> Result<commissioning_fixture::Reading, Fault> {
        self.commissioning
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(owner, _, _)| *owner == id)
            .map(|(_, _, reading)| reading.clone())
            .ok_or(Fault::Gone)
    }

    fn commissioning_sa818_devices(&self) -> Vec<String> {
        vec![
            FIXTURE_SA818_DEVICE.into(),
            FIXTURE_OTHER_SA818_DEVICE.into(),
        ]
    }

    fn commissioning_read_sa818(
        &self,
        id: ResourceId,
        device: &str,
    ) -> Result<crate::commissioning_sa818::Channel, Fault> {
        let reading = self.commissioning_snapshot(id)?;
        if reading.observations.ptt_requested == Some(true) {
            return Err(Fault::Conflict);
        }
        if self.commissioning_sa818_unavailable.load(Ordering::Acquire) {
            return Err(Fault::Unavailable);
        }
        assert!(matches!(
            device,
            FIXTURE_SA818_DEVICE | FIXTURE_OTHER_SA818_DEVICE
        ));
        Ok(crate::commissioning_sa818::Channel {
            device: FIXTURE_SA818_DEVICE.into(),
            rx_hz: 446_100_000,
            offset_hz: self.commissioning_sa818_offset_hz.load(Ordering::Acquire),
            bandwidth: crate::commissioning_sa818::Bandwidth::Wide,
            squelch: 4,
            rx_tone: "0000".into(),
            tx_tone: "0000".into(),
        })
    }

    fn commissioning_program_sa818(
        &self,
        id: ResourceId,
        channel: &crate::commissioning_sa818::Channel,
    ) -> Result<commissioning_fixture::Reading, Fault> {
        let reading = self.commissioning_snapshot(id)?;
        if reading.observations.ptt_requested == Some(true) {
            return Err(Fault::Conflict);
        }
        if channel.device != FIXTURE_SA818_DEVICE {
            return Err(Fault::Missing);
        }
        if self.commissioning_sa818_unavailable.load(Ordering::Acquire) {
            return Err(Fault::Unavailable);
        }
        self.commissioning_sa818_offset_hz
            .store(channel.offset_hz, Ordering::Release);
        if let Some((_, hardware, _)) = self.commissioning.lock().unwrap().as_mut() {
            hardware.sa818_restore = None;
        }
        Ok(reading)
    }

    fn commissioning_retune_sa818(
        &self,
        channel: &crate::commissioning_sa818::Channel,
    ) -> Result<(), Fault> {
        assert!(self.commissioning.lock().unwrap().is_none());
        self.commissioning_sa818_retunes
            .lock()
            .unwrap()
            .push(channel.clone());
        self.commissioning_sa818_retune_errors
            .lock()
            .unwrap()
            .pop_front()
            .map_or(Ok(()), Err)
    }

    fn commissioning_input(
        &self,
        id: ResourceId,
        input: commissioning_fixture::Input,
        profile: Option<&rpt_advanced_core::config::resources::profiles::radio::RadioPortProfile>,
    ) -> Result<commissioning_fixture::Reading, Fault> {
        use commissioning_fixture::{Input, MeasurementState, ResultStatus};
        let mut owner = self.commissioning.lock().unwrap();
        let (_, hardware, reading) = owner
            .as_mut()
            .filter(|(owner, _, _)| *owner == id)
            .ok_or(Fault::Gone)?;
        match input {
            Input::Settings(settings) => {
                if self
                    .commissioning_reject_settings
                    .swap(false, Ordering::AcqRel)
                {
                    return Err(Fault::Unavailable);
                }
                let mut without_profile_edit = reading.settings.clone();
                without_profile_edit.tx_a_gain = settings.tx_a_gain;
                without_profile_edit.tx_b_gain = settings.tx_b_gain;
                assert_eq!(profile.is_none(), without_profile_edit == settings);
                reading.settings = settings;
            }
            Input::Test(_) => reading.observations.ptt_requested = Some(true),
            Input::Stop => reading.observations.ptt_requested = Some(false),
            ref measurement @ (Input::Measure(kind) | Input::Sa818Measure(kind, _)) => {
                if let Input::Sa818Measure(_, channel) = measurement {
                    hardware.sa818_restore = Some(channel.clone());
                }
                self.commissioning_measurements
                    .lock()
                    .unwrap()
                    .push((kind, matches!(measurement, Input::Sa818Measure(_, _))));
                reading.result = Some(ResultStatus {
                    prompt: None,
                    kind,
                    state: MeasurementState::Passed,
                    received: Vec::new(),
                })
            }
            Input::Keepalive => {}
        }
        Ok(reading.clone())
    }

    fn commissioning_finish(
        &self,
        id: ResourceId,
    ) -> Result<commissioning_fixture::PortHardware, Fault> {
        let hardware = self
            .commissioning
            .lock()
            .unwrap()
            .take_if(|(owner, _, _)| *owner == id)
            .map(|(_, hardware, _)| hardware)
            .ok_or(Fault::Gone)?;
        if self
            .commissioning_fail_stage_identity
            .swap(false, Ordering::AcqRel)
        {
            // Arm the next graph allocation on the writer thread after handing off the lease.
            crate::management::graph::fail_next_test_identity();
        }
        Ok(hardware)
    }

    fn commissioning_close(&self, id: ResourceId) -> Result<(), Fault> {
        if self.commissioning_close_refused.load(Ordering::Acquire) {
            return Err(Fault::Conflict);
        }
        self.commissioning_finish(id).map(drop)
    }

    fn voice_request_wait(&self, after_verification: bool, stopping: &AtomicBool) {
        if self
            .voice_request_after_verification
            .load(Ordering::Acquire)
            != after_verification
        {
            return;
        }
        if let Some(arrival) = self.voice_request_arrival.lock().unwrap().take() {
            arrival.send(()).unwrap();
            let timeout = Instant::now() + Duration::from_secs(5);
            while !stopping.load(Ordering::Acquire) {
                assert!(
                    Instant::now() < timeout,
                    "coordinator did not stop voice worker"
                );
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn voice_committed_wait(&self, stopping: &AtomicBool) {
        if let Some(arrival) = self.voice_committed_arrival.lock().unwrap().take() {
            arrival.send(()).unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            while !stopping.load(Ordering::Acquire) {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn status_projection_wait(
        &self,
        after: bool,
        stopping: &AtomicBool,
        connection: &rptadv_peer_support::https::ConnectionProof,
    ) {
        if self.status_projection_after.load(Ordering::Acquire) != after {
            return;
        }
        let disconnect = self
            .status_projection_disconnect_arrival
            .lock()
            .unwrap()
            .take();
        if let Some(arrival) = disconnect {
            arrival.send(()).unwrap();
            let timeout = Instant::now() + Duration::from_secs(5);
            while connection.is_alive() {
                assert!(
                    Instant::now() < timeout,
                    "abandoned connection was not retired"
                );
                thread::sleep(Duration::from_millis(1));
            }
        }
        let arrival = self.status_projection_arrival.lock().unwrap().take();
        if let Some(arrival) = arrival {
            arrival.send(()).unwrap();
            let timeout = Instant::now() + Duration::from_secs(5);
            while !stopping.load(Ordering::Acquire) {
                assert!(Instant::now() < timeout, "coordinator did not stop");
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn supports_speech_model_uploads(&self) -> bool {
        !self.speech_uploads_unavailable.load(Ordering::Acquire)
    }
    fn verify_speech_model(
        &self,
        model: &fs::File,
        config: &fs::File,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), Fault> {
        // The HTTP review exercises transactional upload and sees the actual staged bytes.
        // Native model admission and fallback are covered at the Sherpa adapter boundary.
        if cancelled() {
            return Err(Fault::Unavailable);
        }
        let mut staged = Vec::new();
        let mut reader = model;
        std::io::Read::read_to_end(&mut reader, &mut staged).map_err(|_| Fault::Invalid)?;
        let sidecar: Value = serde_json::from_reader(config).map_err(|_| Fault::Invalid)?;
        assert_eq!(sidecar["audio"]["sample_rate"], 16000);
        if let Some((entered, resume)) = self.speech_verification_pause.lock().unwrap().take() {
            entered.send(()).unwrap();
            let _ = resume.recv();
        }
        if staged == b"abcdef" {
            Ok(())
        } else {
            Err(Fault::Invalid)
        }
    }

    fn supports_radio_preview(&self) -> bool {
        self.preview_enabled.load(Ordering::Acquire)
    }
    fn apply_radio_preview(
        &self,
        port: ResourceId,
        revision: &str,
        generation: u64,
        configuration: Option<&PreparedConfiguration>,
    ) -> Result<(), Fault> {
        let observed = self.observed();
        if observed.active_revision.as_deref() != Some(revision)
            || observed.owners.get(&port) != Some(&generation)
        {
            return Err(Fault::Conflict);
        }
        if configuration.is_none() && self.preview_restore_busy.swap(false, Ordering::AcqRel) {
            return Err(Fault::Conflict);
        }
        *self.preview_transmit.lock().unwrap() = configuration.map(|configuration| {
            let profile = configuration.runtime().radio.port(port).unwrap();
            (
                profile.tx_audio.preemphasis.enabled,
                profile.processing.voice_telemetry.is_some(),
            )
        });
        self.preview_updates
            .lock()
            .unwrap()
            .push(configuration.is_some());
        Ok(())
    }
    fn permits_save(&self, revision: &str) -> bool {
        if let Some((path, next)) = self.commissioning_revision_drift.lock().unwrap().take() {
            let files = WorkingFiles::open(&path).unwrap();
            let guard = files.try_edit().unwrap();
            let tx = Transaction::new(&guard, LIMITS);
            let selected = tx.inspect().unwrap();
            assert_eq!(selected.state.desired.revision.as_str(), revision);
            tx.switch(Some(selected.digest), &next, None, None).unwrap();
        }
        if self
            .inhibit_after_save_admission
            .swap(false, Ordering::AcqRel)
        {
            self.saves_inhibited.store(true, Ordering::Release);
            return true;
        }
        !self.saves_inhibited.load(Ordering::Acquire)
    }
    type Prepared = String;
    fn prepare(&self, configuration: &PreparedConfiguration, rev: &str) -> Result<String, Fault> {
        if self
            .commissioning_storage_unavailable
            .swap(false, Ordering::AcqRel)
        {
            return Err(Fault::Storage);
        }
        let resume = self.resume_preparation.lock().unwrap().take();
        if let Some(resume) = resume {
            resume.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        if self.validate_message_uploads.load(Ordering::Acquire) {
            let media = crate::media::NativeMediaPreparer::new(
                Path::new("ffmpeg"),
                Path::new("unused"),
                30_000,
            )
            .map_err(|_| Fault::Unavailable)?;
            media
                .validate_fixture_uploads(configuration.runtime(), None)
                .map_err(|err| match err {
                    rpt_advanced_core::runtime::RuntimeError::Config(_) => Fault::Invalid,
                    _ => Fault::Unavailable,
                })?;
        }
        for (_, id) in configuration.runtime().registry.port_keys() {
            configuration
                .runtime()
                .radio
                .port(id)
                .ok_or(Fault::Invalid)?;
        }
        *self.prepared_domain.lock().unwrap() = Arc::downgrade(configuration.runtime());
        self.write_late_working_edit(WorkingEditPoint::AfterPrepare);
        Ok(rev.to_owned())
    }
    fn prepare_credentials(
        &self,
        _: &mut String,
        _: &crate::configuration_private::Credentials,
    ) -> Result<(), Fault> {
        self.prepared_credentials.fetch_add(1, Ordering::Relaxed);
        if self.reject_credentials.swap(false, Ordering::AcqRel) {
            Err(Fault::Conflict)
        } else {
            Ok(())
        }
    }
    fn admission_rename_observed(&self) -> bool {
        match self.operation_transition.lock().unwrap().take() {
            Some(OperationTransition::Adopt(revision)) => {
                self.adopt(revision);
            }
            Some(OperationTransition::StopGeneration) => {
                let mut domain = self.domain.lock().unwrap();
                domain.as_mut().unwrap().0.control().stop(0).unwrap();
            }
            None => {}
        }
        let delay = self.operation_admission_delay_ms.swap(0, Ordering::AcqRel);
        if delay != 0 {
            thread::sleep(Duration::from_millis(delay));
        }
        !self.fail_admission.swap(false, Ordering::AcqRel)
    }
    fn after_publication(&self) {
        if let Some(path) = self.contend.lock().unwrap().take() {
            let (acquired, wait) = std::sync::mpsc::channel();
            let (release, hold) = std::sync::mpsc::channel();
            *self.release_competitor.lock().unwrap() = Some(release);
            thread::spawn(move || {
                let store = WorkingFiles::open(&path).unwrap();
                let _guard = store.try_edit().unwrap();
                acquired.send(()).unwrap();
                let _ = hold.recv_timeout(Duration::from_secs(8));
            });
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
        }
    }
    fn before_recovery_recheck(&self) {
        let path = self.confirm_before_recovery.lock().unwrap().take();
        if let Some(path) = path {
            let key = KeyId::new("example").unwrap();
            let files = WorkingFiles::open(&path).unwrap();
            let guard = files.try_edit().unwrap();
            let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
            let selected = tx.inspect().unwrap();
            assert_eq!(selected.state.activation, Activation::Pending);
            tx.record_activation(&selected, Activation::Confirmed)
                .unwrap();
        }
    }
    fn recovery_desired_rename_observed(&self) -> bool {
        self.write_late_working_edit(WorkingEditPoint::AfterDesiredRename);
        !self.fail_selector.swap(false, Ordering::AcqRel)
    }
    fn before_final_inspection(&self) {
        self.final_inspections.fetch_add(1, Ordering::Relaxed);
        if self.remove_key.swap(false, Ordering::AcqRel) {
            fixture_key_available(false);
        }
        if let Some(path) = self.damage_working.lock().unwrap().take() {
            fs::rename(&path, path.with_file_name("test-held-working")).unwrap();
        }
        self.write_late_working_edit(WorkingEditPoint::BeforeFinalInspection);
    }
    fn adopt(&self, revision: String) -> Adoption {
        self.adoptions.fetch_add(1, Ordering::AcqRel);
        if let Some(unlock) = self.release_competitor.lock().unwrap().take() {
            unlock.send(()).unwrap();
        }
        if self.rollback.swap(false, Ordering::AcqRel) {
            return Adoption::observed(AdoptionOutcome::RolledBack);
        }
        if self.hold.load(Ordering::Acquire) {
            let (pending, terminal) = Adoption::pending();
            *self.terminal.lock().unwrap() = Some((revision, terminal));
            return pending;
        }
        self.observed.lock().unwrap().active_revision = Some(revision);
        Adoption::observed(AdoptionOutcome::Confirmed)
    }
    fn inhibit_uncertain(&self, revision: Option<&str>, cause: Fault) {
        self.inhibit_history
            .lock()
            .unwrap()
            .push((revision.map(str::to_owned), cause));
        self.inhibits.fetch_add(1, Ordering::AcqRel);
        if let Some((_, site)) = self.domain.lock().unwrap().as_mut() {
            let _ = site.command(rpt_advanced_core::site::SiteCommand::Inhibit(true), 0);
        }
    }
    fn diagnostic(&self, diagnostic: crate::management::Diagnostic) {
        if let crate::management::Diagnostic::Transport(event) = diagnostic {
            self.transport_events.lock().unwrap().push(event);
        }
        if let crate::management::Diagnostic::Resource(warning) = diagnostic {
            self.resource_warnings.lock().unwrap().push(warning);
        }
        if diagnostic == crate::management::Diagnostic::RecordingCleanup {
            self.recording_cleanup_warning
                .store(true, Ordering::Release);
        }
        if let crate::management::Diagnostic::PrivateSettings(count) = diagnostic {
            self.private_setting_warnings
                .fetch_add(count, Ordering::AcqRel);
        }
        if let crate::management::Diagnostic::SlowSave(phase) = diagnostic
            && let Some(report) = self.report_slow_save.lock().unwrap().take()
        {
            let _ = report.send(phase);
        }
        self.warnings.fetch_add(1, Ordering::AcqRel);
    }
    fn observed(&self) -> Observed {
        let mut snapshot = self.observed.lock().unwrap().clone();
        if thread::current().name() == Some("rpt-voice-messaging")
            && self.voice_reads_until_unavailable.fetch_update(
                Ordering::AcqRel,
                Ordering::Acquire,
                |remaining| remaining.checked_sub(1),
            ) == Ok(1)
        {
            snapshot.active_revision = None;
        }
        snapshot
    }
    fn operation_owner(
        &self,
        target: ResourceId,
        expected: &str,
        _: &rpt_advanced_core::command_language::PreparedAction,
    ) -> Result<OperationOwner, Fault> {
        let replacement = self
            .maintenance_replacement
            .lock()
            .unwrap()
            .take_if(|(port, _)| *port == target);
        if let Some((port, work)) = replacement {
            self.observed.lock().unwrap().owners.insert(port, work.id());
            self.maintenance_ports.lock().unwrap().insert(port, work);
        }
        let observed = self.observed();
        if observed.active_revision.as_deref() != Some(expected) {
            return Err(Fault::Conflict);
        }
        if let Some(work) = self.maintenance_ports.lock().unwrap().get(&target) {
            if !work.is_current() || observed.owners.get(&target) != Some(&work.id()) {
                return Err(Fault::Unavailable);
            }
            return Ok(OperationOwner {
                scope: ResourceScope::Port(target),
                generation: Arc::clone(work),
                requires_grant: false,
            });
        }
        let mut domain = self.domain.lock().unwrap();
        let (host, _) = domain.as_mut().ok_or(Fault::Unavailable)?;
        if target != SITE.parse().unwrap() {
            return Err(Fault::Unavailable);
        }
        Ok(OperationOwner {
            scope: self
                .reported_operation_owner
                .lock()
                .unwrap()
                .take()
                .unwrap_or(ResourceScope::Site(target)),
            generation: Arc::new(host.control().work().ok_or(Fault::Unavailable)?),
            requires_grant: false,
        })
    }
    fn maintenance(&self, _: Arc<crate::management::maintenance::Grant>, _: Invocation) -> Effect {
        self.maintenance_attempts.fetch_add(1, Ordering::Relaxed);
        Effect::Rejected
    }
    fn dispatch(&self, expected: &str, intent: Invocation) -> Effect {
        self.dispatch_attempts.fetch_add(1, Ordering::Relaxed);
        let until = Instant::now() + Duration::from_secs(8);
        while self.hold_dispatch.load(Ordering::Acquire) && Instant::now() < until {
            thread::sleep(Duration::from_millis(2));
        }
        if self.observed().active_revision.as_deref() != Some(expected) {
            return Effect::Rejected;
        }
        let rpt_advanced_core::command_language::Action::Site(command) = intent.action else {
            return Effect::Rejected;
        };
        if intent.context.recheck(false).is_err() {
            return Effect::Rejected;
        }
        let mut domain = self.domain.lock().unwrap();
        let Some((_, site)) = domain.as_mut() else {
            return Effect::Rejected;
        };
        if site.command(command, 0).is_err() {
            return Effect::Rejected;
        }
        self.dispatched.fetch_add(1, Ordering::SeqCst);
        Effect::Admitted
    }
}

fn fixture_key_available(available: bool) {
    let key = std::path::PathBuf::from(std::env::var_os("RPTADV_HAL_FIXTURE_KEY").unwrap());
    let parent = key.parent().unwrap();
    let held = key.with_extension("test-held");
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    if available {
        fs::rename(&held, &key).unwrap()
    } else {
        fs::rename(&key, &held).unwrap()
    }
    fs::set_permissions(parent, fs::Permissions::from_mode(0o500)).unwrap();
}
struct Client<'a> {
    pki: &'a Path,
    port: u16,
    proxy: Option<&'a frontend::Proxy>,
}
struct Reply {
    code: u16,
    headers: BTreeMap<String, String>,
    body: Value,
}
struct RawReply {
    code: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}
impl Client<'_> {
    fn send(
        &self,
        method: &str,
        path: &str,
        cond: Option<(&str, &str)>,
        body: Option<&Value>,
    ) -> Reply {
        self.send_as(method, path, cond, body, None)
    }

    fn send_as(
        &self,
        method: &str,
        path: &str,
        cond: Option<(&str, &str)>,
        body: Option<&Value>,
        browser: Option<&str>,
    ) -> Reply {
        self.send_as_account(method, path, cond, body, browser, None)
    }

    fn send_as_account(
        &self,
        method: &str,
        path: &str,
        cond: Option<(&str, &str)>,
        body: Option<&Value>,
        browser: Option<&str>,
        username: Option<&str>,
    ) -> Reply {
        let RawReply {
            code,
            headers,
            body,
        } = self.send_raw_as_account(method, path, cond, body, browser, username);
        Reply {
            code,
            headers,
            body: if code == 204 {
                assert!(body.is_empty());
                Value::Null
            } else {
                serde_json::from_slice(&body).unwrap_or_else(|_| {
                    panic!("expected JSON for {method} {path}, got status {code}")
                })
            },
        }
    }

    fn send_raw_as_account(
        &self,
        method: &str,
        path: &str,
        cond: Option<(&str, &str)>,
        body: Option<&Value>,
        browser: Option<&str>,
        username: Option<&str>,
    ) -> RawReply {
        self.send_raw_with_identity(method, path, cond, body, browser.is_some(), |c| {
            if let Some(subject) = browser {
                c.args([
                    "--header",
                    "Origin: https://console.local",
                    "--header",
                    "X-Rpt-Advanced-Oidc-Issuer: https://fixture.local/realms/test",
                    "--header",
                    &format!("X-Rpt-Advanced-Oidc-Subject: {subject}"),
                ]);
            }
            if let Some(username) = username {
                c.args([
                    "--header",
                    &format!("X-Rpt-Advanced-Linux-Username: {username}"),
                ]);
            }
        })
    }

    fn send_raw_with_identity(
        &self,
        method: &str,
        path: &str,
        cond: Option<(&str, &str)>,
        body: Option<&Value>,
        proxy_certificate: bool,
        identity: impl FnOnce(&mut Command),
    ) -> RawReply {
        self.try_send_raw_with_identity(method, path, cond, body, proxy_certificate, identity)
            .unwrap_or_else(|output| {
                panic!(
                    "curl transport failed for {method} {path}: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
            })
    }

    fn try_send_raw_with_identity(
        &self,
        method: &str,
        path: &str,
        cond: Option<(&str, &str)>,
        body: Option<&Value>,
        proxy_certificate: bool,
        identity: impl FnOnce(&mut Command),
    ) -> Result<RawReply, std::process::Output> {
        let mut c = Command::new("curl");
        let certificate = if proxy_certificate { "nginx" } else { "cli" };
        c.args([
            "--silent",
            "--show-error",
            "--noproxy",
            "*",
            "--max-time",
            "10",
            "--http1.1",
            "--dump-header",
            "-",
            "--request",
            method,
            "--header",
            "Host: localhost",
            "--cacert",
        ])
        .arg(self.pki.join("backend.pem"))
        .arg("--cert")
        .arg(self.pki.join(format!("{certificate}.pem")))
        .arg("--key")
        .arg(self.pki.join(format!("{certificate}.key")));
        identity(&mut c);
        if let Some(proxy) = self.proxy {
            c.args([
                "--user",
                "user:fixture-password",
                "--header",
                "Origin: https://console.local",
                "--header",
            ])
            .arg(format!("X-CSRF-Token: {}", proxy.csrf));
        }
        if let Some((k, v)) = cond {
            if k == "Accept-Encoding" {
                c.arg("--compressed");
            }
            c.arg("--header").arg(format!("{k}: {v}"));
        }
        c.arg(format!("https://localhost:{}{path}", self.port));
        let output = if let Some(body) = body {
            let mut curl = c
                .arg("--header")
                .arg(if method == "PATCH" {
                    "Content-Type: application/json-patch+json"
                } else {
                    "Content-Type: application/hal+json"
                })
                .args(["--data-binary", "@-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            serde_json::to_writer(curl.stdin.take().unwrap(), body).unwrap();
            curl.wait_with_output().unwrap()
        } else {
            c.output().unwrap()
        };
        if !output.status.success() {
            return Err(output);
        }
        let boundary = output
            .stdout
            .windows(4)
            .position(|chunk| chunk == b"\r\n\r\n")
            .unwrap();
        let mut lines = std::str::from_utf8(&output.stdout[..boundary])
            .unwrap()
            .lines();
        let code = lines
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers = lines
            .map(|l| {
                let (k, v) = l.split_once(':').unwrap();
                (k.to_lowercase(), v.trim().into())
            })
            .collect();
        Ok(RawReply {
            code,
            headers,
            body: output.stdout[boundary + 4..].to_vec(),
        })
    }
    fn get(&self, path: &str) -> Reply {
        self.send("GET", path, None, None)
    }
    fn etag(&self, path: &str) -> String {
        let r = self.get(path);
        assert_eq!(r.code, 200, "{path}");
        r.headers["etag"].clone()
    }
    fn edit(&self, m: &str, p: &str, b: Option<&Value>) -> Reply {
        let tag = self.etag(p);
        self.send(m, p, Some(("If-Match", &tag)), b)
    }
    fn ready(&self) {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            let r = self.get("/api/v1/health/");
            if r.body["status"]["historical_activation"] == "confirmed"
                && r.body["status"]["desired_revision"] == r.body["status"]["active_revision"]
            {
                return;
            }
            assert!(
                Instant::now() < until,
                "activation did not finish: {:?}",
                r.body["status"]
            );
            thread::sleep(Duration::from_millis(4));
        }
    }
}

fn live_radio_preview(
    client: &Client<'_>,
    runtime: &RuntimeFixture,
    port: &str,
    port_id: &str,
    site_metadata: &Path,
) {
    let resource_id = port_id.parse().unwrap();
    runtime
        .observed
        .lock()
        .unwrap()
        .owners
        .insert(resource_id, 17);
    let section = format!("{port}rx/audio/");
    let saved = client.get(&section);
    let collection = saved.body["_links"]["rpt:preview"]["href"]
        .as_str()
        .unwrap();
    let first = format!("{collection}1136ca71-4894-46cb-8280-6e3c4e71a45d/");
    let second = format!("{collection}4436ca71-4894-46cb-8280-6e3c4e71a45d/");
    let draft = json!({"base_etag": saved.headers["etag"], "configuration":{
        "input_gain_db": -4, "unknown_key": "expect-no-echo"
    }});
    let fresh = Some(("If-None-Match", "*"));
    let edit = |method, path, condition, body| {
        client.send_as(method, path, condition, body, Some("alice"))
    };
    let advertised = edit("GET", collection, None, None);
    assert_eq!(advertised.code, 200, "{}", advertised.body);
    assert_eq!(advertised.headers["content-type"], "application/hal+json");
    let links = &advertised.body["_links"];
    assert_eq!(links["self"]["href"], collection);
    assert_eq!(links["up"]["href"], section);
    assert_eq!(
        links["rpt:member"],
        json!({"href":format!("{collection}{{request}}/"),"templated":true})
    );

    let authored = Some(("If-Match", saved.headers["etag"].as_str()));
    assert_eq!(edit("DELETE", &first, authored, None).code, 404);
    assert_eq!(edit("PUT", &first, authored, Some(&draft)).code, 412);
    let missing_port = first.replace(port_id, "361c602c-7664-4600-990d-6bd6cae4b32c");
    assert_eq!(edit("GET", &missing_port, None, None).code, 404);
    assert_eq!(
        edit(
            "PUT",
            &first,
            Some(("If-None-Match", &saved.headers["etag"])),
            Some(&draft)
        )
        .code,
        412
    );
    assert!(runtime.preview_updates.lock().unwrap().is_empty());
    assert_eq!(client.get(&section).headers["etag"], saved.headers["etag"]);

    assert_eq!(client.send("PUT", &first, fresh, Some(&draft)).code, 403);
    assert_eq!(edit("PUT", &first, None, Some(&draft)).code, 428);
    let oversized = json!({"base_etag": saved.headers["etag"], "configuration":{
        "input_gain_db": -4, "extra": "x".repeat(1024 * 1024)
    }});
    assert_eq!(
        client
            .send_raw_as_account("PUT", &first, fresh, Some(&oversized), Some("alice"), None)
            .code,
        413
    );
    assert_eq!(edit("GET", &first, None, None).code, 404);
    assert!(runtime.preview_updates.lock().unwrap().is_empty());
    let original = fs::read(site_metadata).unwrap();
    let mut edited: Value = serde_json::from_slice(&original).unwrap();
    edited["configuration"]["name"] = json!("Working site name");
    let working = serde_json::to_vec(&edited).unwrap();
    fs::write(site_metadata, &working).unwrap();
    let refused = edit("PUT", &first, fresh, Some(&draft));
    assert_eq!(refused.code, 409, "{}", refused.body);
    assert_eq!(refused.body["error"], "conflict");
    assert_eq!(edit("GET", &first, None, None).code, 404);
    assert!(runtime.preview_updates.lock().unwrap().is_empty());
    assert_eq!(fs::read(site_metadata).unwrap(), working);
    fs::write(site_metadata, original).unwrap();

    let applied = edit("PUT", &first, fresh, Some(&draft));
    assert_eq!(applied.code, 201, "{}", applied.body);
    assert_eq!(applied.body["phase"], "applied");
    assert_eq!(applied.body["configuration"], json!({"input_gain_db":-4}));
    let matched = Some(("If-Match", applied.headers["etag"].as_str()));
    let wrong_section = first.replace("/rx/audio/", "/tx/audio/");
    assert_eq!(edit("GET", &wrong_section, None, None).code, 404);
    let mut changed_base = draft.clone();
    changed_base["base_etag"] = json!(applied.headers["etag"]);
    assert_eq!(edit("PUT", &first, matched, Some(&changed_base)).code, 412);

    runtime.saves_inhibited.store(true, Ordering::Release);
    let restoring = edit("GET", &first, None, None);
    assert_eq!(restoring.code, 200);
    assert_eq!(restoring.body["phase"], "restoring");
    assert_eq!(
        restoring.body["configuration"],
        applied.body["configuration"]
    );
    assert_ne!(restoring.headers["etag"], applied.headers["etag"]);
    assert_eq!(
        edit(
            "PUT",
            &first,
            Some(("If-Match", &restoring.headers["etag"])),
            Some(&draft)
        )
        .code,
        410
    );
    runtime.saves_inhibited.store(false, Ordering::Release);
    let active_revision = runtime.observed.lock().unwrap().active_revision.take();
    assert_eq!(edit("GET", &first, None, None).code, 410);
    runtime.observed.lock().unwrap().active_revision = active_revision;
    let same = edit(
        "PUT",
        &first,
        Some(("If-Match", &applied.headers["etag"])),
        Some(&draft),
    );
    assert_eq!(same.code, 200);
    assert_eq!(same.headers["etag"], applied.headers["etag"]);
    assert_eq!(*runtime.preview_updates.lock().unwrap(), [true]);
    assert_eq!(edit("PUT", &second, fresh, Some(&draft)).code, 409);
    assert_eq!(
        client.send_as("GET", &first, None, None, Some("bob")).code,
        404
    );
    let patch = json!([{"op":"replace","path":"/configuration/input_gain_db","value":-8}]);
    let modified = edit(
        "PATCH",
        &first,
        Some(("If-Match", &applied.headers["etag"])),
        Some(&patch),
    );
    assert_eq!(modified.code, 200, "{}", modified.body);
    assert_eq!(modified.body["configuration"], json!({"input_gain_db":-8}));
    assert_eq!(client.get(&section).headers["etag"], saved.headers["etag"]);
    assert_eq!(
        edit(
            "DELETE",
            &first,
            Some(("If-Match", &applied.headers["etag"])),
            None
        )
        .code,
        412
    );
    let active = edit("GET", &first, None, None);
    assert_eq!(active.code, 200);
    assert_eq!(active.headers["etag"], modified.headers["etag"]);
    assert_eq!(active.body["configuration"], modified.body["configuration"]);

    runtime
        .observed
        .lock()
        .unwrap()
        .owners
        .insert(resource_id, 18);
    assert_eq!(edit("GET", &first, None, None).code, 410);
    assert_eq!(
        edit(
            "DELETE",
            &first,
            Some(("If-Match", &modified.headers["etag"])),
            None
        )
        .code,
        410
    );
    assert_eq!(edit("GET", &first, None, None).code, 404);
    assert_eq!(*runtime.preview_updates.lock().unwrap(), [true, true]);

    let replacement = edit("PUT", &second, fresh, Some(&draft));
    assert_eq!(replacement.code, 201, "{}", replacement.body);
    assert_eq!(
        edit(
            "DELETE",
            &second,
            Some(("If-Match", &replacement.headers["etag"])),
            None
        )
        .code,
        204
    );
    assert_eq!(edit("GET", &second, None, None).code, 404);
    assert_eq!(
        *runtime.preview_updates.lock().unwrap(),
        [true, true, true, false]
    );
    let persisted = client.get(&section);
    assert_eq!(persisted.headers["etag"], saved.headers["etag"]);
    assert_eq!(persisted.body, saved.body);

    let session = format!("{collection}5536ca71-4894-46cb-8280-6e3c4e71a45d/");
    let updates = runtime.preview_updates.lock().unwrap().len();
    assert_eq!(edit("PUT", &session, fresh, Some(&draft)).code, 201);
    assert_eq!(edit("PUT", &session, fresh, Some(&draft)).code, 412);
    let mut fields = saved.body["configuration"].clone();
    fields["input_gain_db"] = json!(-2);
    let previous_revision = runtime.observed().active_revision.unwrap();
    let request = json!({"configuration":fields});
    runtime.preview_restore_busy.store(true, Ordering::Release);
    let refused = client.edit("PUT", &section, Some(&request));
    assert_eq!(refused.code, 409, "{}", refused.body);
    assert!(!runtime.preview_restore_busy.load(Ordering::Acquire));
    assert_eq!(client.get(&section).headers["etag"], saved.headers["etag"]);
    assert_eq!(
        runtime.observed().active_revision.as_deref(),
        Some(previous_revision.as_str())
    );
    let retained = edit("GET", &session, None, None);
    assert_eq!(retained.code, 200, "{}", retained.body);
    assert_eq!(retained.body["phase"], "applied");
    assert_eq!(&runtime.preview_updates.lock().unwrap()[updates..], &[true]);

    let committed = client.edit("PUT", &section, Some(&request));
    assert_eq!(committed.code, 202, "{}", committed.body);
    client.ready();
    assert_eq!(edit("GET", &session, None, None).code, 404);
    assert_eq!(
        &runtime.preview_updates.lock().unwrap()[updates..],
        &[true, false]
    );
    let persisted = client.get(&section);
    assert_eq!(persisted.body["configuration"], fields);
    let new_draft =
        json!({"base_etag":persisted.headers["etag"], "configuration":{"input_gain_db":-3}});
    // A current saved validator does not authorize a preview on the prior active revision.
    let active_revision = runtime
        .observed
        .lock()
        .unwrap()
        .active_revision
        .replace(previous_revision);
    assert_eq!(edit("PUT", &session, fresh, Some(&new_draft)).code, 409);
    runtime.observed.lock().unwrap().active_revision = active_revision;
    assert_eq!(
        client.get(&section).headers["etag"],
        persisted.headers["etag"]
    );
    assert_eq!(
        &runtime.preview_updates.lock().unwrap()[updates..],
        &[true, false]
    );
    assert_eq!(edit("PUT", &session, fresh, Some(&new_draft)).code, 201);
    // A new physical owner starts with saved settings. Its configuration save
    // must discard the old preview without restoring it on the new radio.
    runtime
        .observed
        .lock()
        .unwrap()
        .owners
        .insert(resource_id, 19);
    let restored = client.edit(
        "PUT",
        &section,
        Some(&json!({"configuration":saved.body["configuration"]})),
    );
    assert_eq!(restored.code, 202, "{}", restored.body);
    client.ready();
    assert_eq!(edit("GET", &session, None, None).code, 404);
    assert_eq!(
        &runtime.preview_updates.lock().unwrap()[updates..],
        &[true, false, true]
    );
    assert_eq!(
        client.get(&section).body["configuration"],
        saved.body["configuration"]
    );

    // Removing a port override in preview must inherit the site's disabled
    // preemphasis while retaining the rest of the port's authored TX graph.
    let tx = format!("{port}tx/audio/");
    let processing = json!({"enabled":true,"input_gain_db":0,"output_gain_db":0});
    let saved_config = json!({
        "preemphasis":{"enabled":true,"corner_hz":300},
        "processing":processing
    });
    assert_eq!(
        client
            .edit("PUT", &tx, Some(&json!({"configuration": saved_config})))
            .code,
        202
    );
    client.ready();
    let saved = client.send("GET", &tx, Some(("Accept-Encoding", "gzip")), None);
    assert_eq!(saved.code, 200);
    assert_eq!(saved.headers["content-encoding"], "gzip");
    assert!(saved.headers["etag"].ends_with("-gzip\""));
    assert_eq!(saved.body["configuration"], saved_config);
    let target = format!("{tx}preview/1136ca71-4894-46cb-8280-6e3c4e71a45d/");
    let preview_config = json!({"preemphasis":{"corner_hz":300},"processing":processing});
    let draft = json!({"base_etag":saved.headers["etag"],"configuration":preview_config});
    let stale = json!({"base_etag":format!("\"{}-gzip\"", "0".repeat(64)),
        "configuration":preview_config});
    assert_eq!(edit("PUT", &target, fresh, Some(&stale)).code, 412);
    let applied = edit("PUT", &target, fresh, Some(&draft));
    assert_eq!(applied.code, 201, "{}", applied.body);
    assert_eq!(applied.body["phase"], "applied");
    assert_eq!(applied.body["configuration"], preview_config);
    assert_eq!(
        *runtime.preview_transmit.lock().unwrap(),
        Some((false, true))
    );
    let identity = client.etag(&tx);
    let identity_draft = json!({"base_etag":identity,"configuration":preview_config});
    let renewed = edit(
        "PUT",
        &target,
        Some(("If-Match", &applied.headers["etag"])),
        Some(&identity_draft),
    );
    assert_eq!(renewed.code, 200, "{}", renewed.body);
    assert_eq!(renewed.headers["etag"], applied.headers["etag"]);
    let patch = json!([{"op":"add","path":"/configuration/preemphasis/enabled","value":true}]);
    let enabled = edit(
        "PATCH",
        &target,
        Some(("If-Match", &applied.headers["etag"])),
        Some(&patch),
    );
    assert_eq!(enabled.code, 200, "{}", enabled.body);
    assert_eq!(
        *runtime.preview_transmit.lock().unwrap(),
        Some((true, true))
    );
    assert_eq!(
        edit(
            "DELETE",
            &target,
            Some(("If-Match", &enabled.headers["etag"])),
            None
        )
        .code,
        204
    );
    assert_eq!(*runtime.preview_transmit.lock().unwrap(), None);
    assert_eq!(client.get(&tx).body["configuration"], saved_config);

    let section = format!("{port}interface/");
    let saved = client.get(&section);
    let collection = saved.body["_links"]["rpt:preview"]["href"]
        .as_str()
        .unwrap();
    let member = format!("{collection}1136ca71-4894-46cb-8280-6e3c4e71a45d/");
    let mut configuration = saved.body["configuration"].clone();
    configuration["audio"]["output_a_gain_db"] = json!(-4);
    let draft = json!({"base_etag": saved.headers["etag"], "configuration": configuration});
    let mut invalid = draft.clone();
    invalid["configuration"]["audio"]["device_identifier"] = json!("a-different-device");
    assert_eq!(edit("PUT", &member, fresh, Some(&invalid)).code, 422);
    let applied = edit("PUT", &member, fresh, Some(&draft));
    assert_eq!(applied.code, 201, "{}", applied.body);
    assert_eq!(
        applied.body["configuration"]["audio"]["output_a_gain_db"],
        -4
    );
    let matched = Some(("If-Match", applied.headers["etag"].as_str()));
    assert_eq!(edit("DELETE", &member, matched, None).code, 204);
    assert_eq!(client.get(&section).body, saved.body);

    runtime.observed.lock().unwrap().owners.remove(&resource_id);
}

fn typed_profiles(client: &Client<'_>, site: &str, port: &str) {
    let effective = |path: &str| path.replacen("/configuration/", "/effective/", 1);
    let write = |path: &str, fields: Value| {
        let result = client.edit("PUT", path, Some(&json!({"configuration":fields})));
        assert_eq!(result.code, 202, "PUT {path}: {}", result.body);
        client.ready();
    };
    let create = |path: &str, key: &str, fields: Value| {
        let result = client.edit(
            "POST",
            path,
            Some(&json!({"key":key,"configuration":fields})),
        );
        assert_eq!(result.code, 201, "POST {path}: {}", result.body);
        client.ready();
        result.headers["location"].clone()
    };
    let remove = |path: &str| {
        let result = client.edit("DELETE", path, None);
        assert_eq!(result.code, 202, "DELETE {path}: {}", result.body);
        client.ready();
    };
    let site_audio = format!("{site}rx/audio/");
    let port_audio = format!("{port}rx/audio/");
    write(&site_audio, json!({"enabled":false,"input_gain_db":4}));
    write(
        &port_audio,
        json!({"input_gain_db":"invalid","unrelated":true,"output_gain_db":2}),
    );
    assert_eq!(
        client.get(&port_audio).body["configuration"],
        json!({"output_gain_db":2})
    );
    let view = client.get(&effective(&port_audio));
    assert_eq!(view.body["effective"]["enabled"], false);
    assert_eq!(
        view.body["meta"]["sources"]["/input_gain_db"]["href"],
        site_audio
    );
    assert_eq!(
        view.body["meta"]["sources"]["/output_gain_db"]["href"],
        port_audio
    );
    let iface = format!("{site}interface/");
    let child_iface = format!("{port}interface/");
    let site_signal = format!("{site}rx/signaling/");
    let signal = format!("{port}rx/signaling/");
    write(&child_iface, json!({"parallel":{"inputs":{"12":"cor"}}}));
    write(&site_signal, json!({"squelch":{"source":"parallel"}}));
    let deferred = client.get(&effective(&site_signal)).body;
    assert_eq!(deferred["effective"]["squelch"]["source"], "parallel");
    assert!(deferred["effective"]["squelch"].get("pin").is_none());
    assert!(
        deferred["meta"]["deferred_relationships"]
            .as_array()
            .unwrap()
            .contains(&json!("pin"))
    );
    let inherited = client.get(&effective(&signal)).body;
    assert_eq!(inherited["effective"]["squelch"]["pin"], json!([12]));
    assert_eq!(
        inherited["meta"]["sources"]["/squelch/pin"],
        json!({"kind":"derived","sources":[{"href":child_iface}]})
    );
    write(&site_signal, json!({}));
    write(
        &iface,
        json!({"parallel":{"inputs":{"10":"cor","13":"cor","15":""}}}),
    );
    write(&signal, json!({"squelch":{"source":"parallel"}}));
    let signal_view = client.get(&effective(&signal));
    assert_eq!(
        signal_view.body["effective"]["squelch"]["pin"],
        json!([10, 12, 13])
    );
    assert_eq!(
        signal_view.body["meta"]["sources"]["/squelch/pin"],
        json!({"kind":"derived","sources":[{"href":iface},{"href":child_iface}]})
    );
    write(
        &signal,
        json!({"squelch":{"enabled":false,"source":"parallel","pin":[15]}}),
    );
    let disabled = client.get(&effective(&signal)).body;
    assert_eq!(disabled["effective"]["squelch"]["enabled"], false);
    assert_eq!(disabled["effective"]["squelch"]["pin"], json!([15]));
    assert_eq!(disabled["meta"]["sources"]["/squelch/pin"]["href"], signal);
    let unused = client.get(&effective(&child_iface)).body;
    assert_eq!(unused["effective"]["parallel"]["inputs"]["15"], "");
    assert_eq!(
        unused["meta"]["sources"]["/parallel/inputs/15"]["href"],
        iface
    );
    write(&signal, json!({"squelch":{"source":"parallel","pin":[12]}}));
    let cleared = client.get(&effective(&child_iface));
    assert_eq!(cleared.body["effective"]["parallel"]["inputs"]["10"], "");
    assert_eq!(
        cleared.body["meta"]["sources"]["/parallel/inputs/10"],
        json!({"kind":"derived","sources":[{"href":iface},{"href":signal}]}),
        "cleared connector role provenance"
    );
    let tx = format!("{port}tx/signaling/");
    for (output, pointer, idle) in [
        (
            json!({"source":"radio_interface_gpio","pin":[1],"inverted":true}),
            "/gpio/pins/1",
            "out1",
        ),
        (
            json!({"source":"parallel","pin":[2]}),
            "/parallel/outputs/2",
            "out0",
        ),
    ] {
        write(
            &tx,
            json!({"ctcss":{"enabled":true,"source":"external","output":output}}),
        );
        let wired = client.get(&effective(&child_iface));
        assert_eq!(wired.body["effective"].pointer(pointer), Some(&json!(idle)));
        assert_eq!(
            wired.body["meta"]["sources"][pointer],
            json!({"kind":"derived","sources":[{"href":tx}]}),
            "encoder idle output provenance"
        );
    }
    write(&tx, json!({}));
    let memories = format!("{port}memories/");
    let memory = |freq: Value| json!({"frequency":freq,"mode":"FM","offset":{"enabled":false,"direction":"plus","frequency":0.6},"rx_ctcss":{"enabled":false,"frequency":100},"tx_ctcss":{"enabled":false,"frequency":100}});
    let mut repeater = memory(json!(444.987654));
    repeater["offset"] = json!({"enabled":true,"direction":"minus","frequency":5});
    let rows = json!([memory(json!(146.520001)), repeater]);
    write(&memories, json!({"entries":rows}));
    let mv = client.get(&effective(&memories));
    assert_eq!(
        mv.body["effective"]["entries"][1]["frequency"],
        json!(444.987654)
    );
    assert_eq!(
        mv.body["effective"]["entries"][1]["offset"],
        json!({"enabled":true,"direction":"minus","frequency":5})
    );
    assert_eq!(mv.body["meta"]["sources"]["/entries"]["href"], memories);
    let scans = format!("{site}scan-lists/");
    write(&scans, json!({"a/b~c":{"selector":1,"members":[2]}}));
    let sv = client.get(&effective(&scans));
    assert!(
        sv.body["meta"]["deferred_relationships"].is_array(),
        "{}",
        sv.body
    );
    let port_scans = client.get(&effective(&format!("{port}scan-lists/")));
    assert_eq!(
        port_scans.body["meta"]["sources"]["/a~1b~0c/members"]["href"],
        scans
    );
    let tag = client.etag(&memories);
    assert_eq!(
        client
            .edit(
                "PUT",
                &memories,
                Some(&json!({"configuration":{"entries":[memory(json!(145.1))]}}))
            )
            .code,
        409
    );
    assert_eq!(client.etag(&memories), tag);
    let local_scans = format!("{port}scan-lists/");
    write(&local_scans, json!({"a/b~c":{"selector":1,"members":[2]}}));
    write(&scans, json!({"a/b~c":{"timing":{"dwell_ms":750}}}));
    let template = client.get(&effective(&scans)).body;
    let row = &template["effective"]["a/b~c"];
    assert_eq!(row["timing"]["dwell_ms"], 750);
    let deferred = template["meta"]["deferred_relationships"]
        .as_array()
        .unwrap();
    for field in ["selector", "members"] {
        assert!(row.get(field).is_none());
        assert!(deferred.contains(&json!(field)));
    }
    let completed = client.get(&effective(&local_scans)).body;
    let row = &completed["effective"]["a/b~c"];
    assert_eq!(row["selector"], 1);
    assert_eq!(row["members"], json!([2]));
    assert_eq!(row["timing"]["dwell_ms"], 750);
    let sources = &completed["meta"]["sources"];
    assert_eq!(sources["/a~1b~0c/timing/dwell_ms"]["href"], scans);
    assert_eq!(sources["/a~1b~0c/members"]["href"], local_scans);
    write(&scans, json!({}));
    write(&local_scans, json!({}));
    let messages = format!("{site}telemetry/messages/");
    let msg = create(&messages, "hal-note", json!({"content":"Station ready"}));
    let alternate = create(
        &messages,
        "hal-alternate",
        json!({"content":"Station unavailable"}),
    );
    let roster = client.get(&messages);
    assert_eq!(roster.code, 200, "{}", roster.body);
    let members = roster.body["configuration"]["members"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    let duplicate = json!({"key":"hal-note","configuration":{"content":"Conflicting message"}});
    let rejected = client.edit("POST", &messages, Some(&duplicate));
    assert_eq!(rejected.code, 409, "{}", rejected.body);
    let foreign = port.rsplit_terminator('/').next().unwrap();
    for requested in [
        json!([members[0], members[0]]),
        json!([members[0], foreign]),
    ] {
        let patch = json!([{"op":"replace","path":"/configuration/members","value":requested}]);
        let rejected = client.edit("PATCH", &messages, Some(&patch));
        assert_eq!(rejected.code, 409, "{}", rejected.body);
    }
    let unchanged = client.get(&messages);
    assert_eq!(unchanged.code, 200, "{}", unchanged.body);
    assert_eq!(unchanged.headers["etag"], roster.headers["etag"]);
    assert_eq!(
        unchanged.body["configuration"],
        roster.body["configuration"]
    );

    let collection = effective(&format!("{port}telemetry/messages/"));
    let canonical = client.get(&collection);
    assert_eq!(canonical.code, 200, "{}", canonical.body);
    let members = canonical.body["effective"]["members"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    for authored in [&msg, &alternate] {
        assert!(members.contains(&json!(authored.rsplit_terminator('/').next().unwrap())));
    }
    let first_url = format!("{collection}?offset=0&limit=1");
    let first = client.get(&first_url);
    assert_eq!(first.code, 200, "{}", first.body);
    let next_url = first.body["_links"]["next"]["href"].as_str().unwrap();
    assert_eq!(next_url, format!("{collection}?offset=1&limit=1"));
    let second = client.get(next_url);
    assert_eq!(second.code, 200, "{}", second.body);
    assert!(first.body["_links"].get("prev").is_none());
    assert!(second.body["_links"].get("next").is_none());
    assert_eq!(second.body["_links"]["prev"]["href"], first_url);
    for (page, url, id) in [
        (&first, first_url.as_str(), &members[0]),
        (&second, next_url, &members[1]),
    ] {
        let href = format!("{collection}{}/", id.as_str().unwrap());
        assert_eq!(page.body["_links"]["canonical"]["href"], collection);
        assert_eq!(page.body["_links"]["self"]["href"], url);
        assert_eq!(
            page.body["effective"]["members"],
            canonical.body["effective"]["members"]
        );
        assert_eq!(
            page.body["_embedded"]["item"],
            json!([{"id":id,"_links":{"self":{"href":href}}}])
        );
    }
    let href = first.body["_embedded"]["item"][0]["_links"]["self"]["href"]
        .as_str()
        .unwrap();
    let inherited = client.get(href);
    assert_eq!(inherited.code, 200, "{}", inherited.body);
    let source = inherited.body["_links"]["rpt:source"]["href"]
        .as_str()
        .unwrap();
    assert_eq!(
        source,
        format!("{messages}{}/", members[0].as_str().unwrap())
    );
    let authored = client.get(source);
    assert_eq!(authored.code, 200, "{}", authored.body);
    assert!(authored.body["configuration"]["content"].is_string());
    assert_eq!(
        inherited.body["effective"]["content"],
        authored.body["configuration"]["content"]
    );
    let curie = inherited.body["_links"]["curies"][0]["href"]
        .as_str()
        .unwrap();
    let relation = client.get(&curie.replace("{rel}", "source"));
    assert_eq!(relation.code, 200, "{}", relation.body);
    assert_eq!(relation.body["relation"], "source");

    let tails = format!("{port}telemetry/tails/");
    let tail = create(&tails, "current", json!({"content":"{ hal-note }"}));
    assert_eq!(
        client.get(&effective(&tail)).body["_links"]["rpt:messages"][0]["href"],
        msg
    );
    let tag = client.etag(&msg);
    assert_eq!(client.edit("DELETE", &msg, None).code, 409);
    assert_eq!(client.etag(&msg), tag);
    write(&msg, json!({"content":"Station available"}));
    remove(&tail);
    remove(&msg);
    remove(&alternate);
    let groups = format!("{port}permanent-groups/");
    let group = create(
        &groups,
        "home",
        json!({"remote_node":["1234","2345"],"group_name":"Local group"}),
    );
    assert_eq!(
        client.get(&effective(&group)).body["effective"]["remote_node"],
        json!(["1234", "2345"])
    );
    assert_eq!(
        client
            .edit(
                "POST",
                &groups,
                Some(&json!({"key":"duplicate","configuration":{"remote_node":["2345"]}}))
            )
            .code,
        409
    );
    remove(&group);
    let site_account = format!("{site}protocol-defaults/allstarlink/");
    assert_eq!(
        client.get(site).body["_links"]["rpt:allstarlink-codecs"]["href"],
        site_account
    );
    write(&site_account, json!({"node_number":4242}));
    let inherited = create(
        &format!("{site}permanent-groups/"),
        "monitor",
        json!({"remote_node":["4242"]}),
    );
    let accounts = format!("{port}protocols/allstarlink/");
    assert!(
        client.get(&accounts).body["_links"]["item"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let tag = client.etag(&accounts);
    assert_eq!(
        client
            .edit("POST", &accounts, Some(&json!({"configuration":{}})))
            .code,
        409
    );
    assert_eq!(client.etag(&accounts), tag);
    let other = client.edit(
        "POST",
        &accounts,
        Some(&json!({"configuration":{"node_number":4343}})),
    );
    assert_eq!(other.code, 201, "{}", other.body);
    client.ready();
    remove(&other.headers["location"]);
    remove(&inherited);
    write(&site_account, json!({}));
    let sensors = format!("{site}sensors/");
    let sensor = create(
        &sensors,
        "board",
        json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp1"}}),
    );
    let station_alarm = create(
        &format!("{site}alarms/"),
        "hot",
        json!({"enabled":true,"source":"board","condition":"above","trip_value":37,"clear_value":34}),
    );
    let alarm = create(&format!("{port}alarms/"), "hot", json!({"trip_value":41}));
    let view = client.get(&effective(&alarm));
    assert_eq!(view.body["effective"]["source"], "board");
    assert_eq!(view.body["effective"]["trip_value"], 41);
    assert_eq!(
        view.body["meta"]["sources"]["/source"]["href"],
        station_alarm
    );
    assert_eq!(client.edit("DELETE", &sensor, None).code, 409);
    remove(&alarm);
    remove(&station_alarm);
    remove(&sensor);
    let endpoint = |line: &str| json!({"enabled":true,"source":{"type":"gpiod","device":"gpiochip0","line":line}});
    let port_outputs = format!("{port}outputs/");
    let rejected = client.edit(
        "POST",
        &port_outputs,
        Some(&json!({"key":"drive","configuration":endpoint("1")})),
    );
    assert_eq!(
        rejected.code, 405,
        "ports cannot declare shared hardware outputs"
    );
    let site_outputs = format!("{site}outputs/");
    let output = create(&site_outputs, "drive", endpoint("1"));
    let tag = client.etag(&site_outputs);
    let claim = client.edit(
        "POST",
        &site_outputs,
        Some(&json!({"key":"alias","configuration":endpoint("01")})),
    );
    assert_eq!(
        claim.code, 409,
        "duplicate GPIO line accepted: {}",
        claim.body
    );
    assert_eq!(client.etag(&site_outputs), tag);
    remove(&output);
}

fn cert(dir: &Path, name: &str) -> CertificateDer<'static> {
    let result = Command::new("openssl")
        .args(["x509", "-outform", "DER", "-in"])
        .arg(dir.join(format!("{name}.pem")))
        .output()
        .unwrap();
    assert!(result.status.success());
    CertificateDer::from(result.stdout)
}

struct ReviewListener {
    frontend: Listener,
    // Dropping the frontend inbox closes TLS admission, even though requests go to the station.
    _frontend_inbox: rptadv_peer_support::https::CoordinatorInbox,
    station: rptadv_peer_support::https::StationListener,
}

impl ReviewListener {
    fn local_addr(&self) -> std::net::SocketAddr {
        self.frontend.local_addr()
    }

    fn poll<R: crate::management::Runtime>(
        &self,
        coordinator: &Coordinator<R>,
        inbox: &mut rptadv_peer_support::https::CoordinatorInbox,
    ) -> bool {
        coordinator.report_listener_events(self.station.take_diagnostics().events());
        coordinator.report_listener_events(self.frontend.take_diagnostics().events());
        coordinator.poll(inbox)
    }
}

fn start_review_listener(
    dir: &Path,
) -> (ReviewListener, rptadv_peer_support::https::CoordinatorInbox) {
    let privkey = Command::new("openssl")
        .args(["pkcs8", "-topk8", "-nocrypt", "-outform", "DER", "-in"])
        .arg(dir.join("server.key"))
        .output()
        .unwrap();
    assert!(privkey.status.success());
    let trust = || {
        ServiceTrust::new(
            vec![cert(dir, "client")],
            ["cli", "nginx", "apache", "appliance-management-probe"]
                .into_iter()
                .map(|service| {
                    (
                        ServiceTrust::leaf_pin(&cert(dir, service)),
                        ServiceId::new(service).unwrap(),
                    )
                })
                .collect(),
        )
        .unwrap()
        .with_browser_principal_proxies([ServiceTrust::leaf_pin(&cert(dir, "nginx"))])
        .unwrap()
    };
    let address = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let socket = dir.join(format!("review-{}.sock", address.port()));
    let uid = rptadv_station_ipc::service_uid();
    let (station, inbox) =
        rptadv_peer_support::https::StationIngress::bind(&socket, uid, Arc::new(trust())).unwrap();
    let (frontend, frontend_inbox) = Listener::start(
        address,
        ServerIdentity::new(
            vec![cert(dir, "server")],
            PrivateKeyDer::try_from(privkey.stdout).unwrap(),
        ),
        trust(),
        OriginPolicy::new(
            vec!["localhost".into(), format!("localhost:{}", address.port())],
            vec!["https://console.local".into()],
        )
        .unwrap()
        .with_station(socket, uid)
        .with_presenter(rptadv_controller_api_client::present),
    )
    .unwrap();
    (
        ReviewListener {
            frontend,
            _frontend_inbox: frontend_inbox,
            station,
        },
        inbox,
    )
}

fn first_status_stream_frame(
    client: &Client<'_>,
    target: &str,
    meter_chain: Option<&str>,
) -> Value {
    let output = Command::new("python3")
        .arg("-c")
        .arg(include_str!("status_websocket.py"))
        .arg(client.pki)
        .arg(client.port.to_string())
        .arg(target)
        .args(meter_chain)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("public status stream JSON")
}

const TEST: &str = "configuration_transaction::tests::http::authenticated_edits_and_receipts_use_the_selected_store";
#[test]
fn authenticated_edits_and_receipts_use_the_selected_store() {
    if std::env::var_os("RPTADV_HAL_TEST_CHILD").is_none() {
        let (fixture, _) = Fixture::new();
        fixture.put("keys/rpt-advanced.aead.example", &[19; 32]);
        let keys = fixture.0.join("keys");
        fs::set_permissions(
            keys.join("rpt-advanced.aead.example"),
            fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        fs::set_permissions(&keys, fs::Permissions::from_mode(0o500)).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", TEST, "--nocapture"])
            .env("CREDENTIALS_DIRECTORY", &keys)
            .env(
                "RPTADV_HAL_FIXTURE_KEY",
                keys.join("rpt-advanced.aead.example"),
            )
            .env("RPTADV_HAL_TEST_CHILD", "1");
        let case = std::env::var("RPTADV_HAL_REVIEW_CASE");
        if case.as_deref() == Ok("managed-external-api") {
            child.env("RUNTIME_DIRECTORY", "/run/rpt-advanced");
        }
        if matches!(
            case.as_deref(),
            Ok("standalone-managed-phone-dial"
                | "standalone-managed-phone-hangup"
                | "standalone-managed-phone-pending"
                | "standalone-managed-phone-progress"
                | "standalone-managed-phone-progress-terminal"
                | "standalone-managed-phone-incoming"
                | "standalone-managed-phone-idle-rtp"
                | "standalone-managed-phone-rtp-handover"
                | "standalone-managed-phone-login-timers"
                | "standalone-managed-phone-login-barge"
                | "standalone-managed-phone-mix-minus")
        ) {
            child.env(
                "RPTADV_TEST_PHONE_AUDIO",
                fixture.0.join("phone-programme.txt"),
            );
        }
        if matches!(
            case.as_deref(),
            Ok("standalone-managed-phone-idle-rtp"
                | "standalone-managed-phone-rtp-handover"
                | "standalone-managed-phone-progress"
                | "standalone-managed-phone-progress-terminal")
        ) {
            child.env("RPTADV_TEST_SIP_IDLE_RTP", "1");
        }
        if case.as_deref() == Ok("standalone-managed-phone-rtp-handover") {
            child.env(
                "RPTADV_TEST_SIP_CARRIER_EDGE",
                fixture.0.join("sip-rf-carrier"),
            );
        }
        if matches!(
            case.as_deref(),
            Ok("standalone-managed-phone-progress" | "standalone-managed-phone-progress-terminal")
        ) {
            child
                .env(
                    "RPTADV_TEST_SIP_PROGRESS_PCM",
                    fixture.0.join("progress.pcm"),
                )
                .env(
                    "RPTADV_TEST_SIP_PROGRESS_PTT",
                    fixture.0.join("progress.ptt"),
                );
        }
        if matches!(
            case.as_deref(),
            Ok("standalone-managed-webrtc-receive-only" | "standalone-managed-webrtc-transceive")
        ) {
            child
                .env("RPTADV_TEST_SIP_IDLE_RTP", "1")
                .env(
                    "RPTADV_TEST_SIP_CARRIER_EDGE",
                    fixture.0.join("webrtc-carrier"),
                )
                .env("RPTADV_TEST_SIP_PROGRESS_PTT", fixture.0.join("webrtc-ptt"))
                .env("RPTADV_TEST_SIP_PROGRESS_PCM", fixture.0.join("webrtc.pcm"));
        }
        let out = child.status().unwrap();
        fs::set_permissions(keys, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(out.success());
        return;
    }
    let (fixture, store) = Fixture::new();
    let key = KeyId::new("example").unwrap();
    {
        let guard = store.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
        first(&tx);
    }
    for (activation, journal) in [
        (Activation::Pending, true),
        (Activation::Pending, false),
        (Activation::Failed, false),
        (Activation::RecoveryRequired, false),
    ] {
        let (startup, handle) = Fixture::new();
        {
            let guard = handle.try_edit().unwrap();
            let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
            let (manifest, bytes) = prepared("startup");
            tx.commit(
                Admission::Provision {
                    store: STORE.parse().unwrap(),
                },
                &tx.inventory().unwrap(),
                &manifest,
                &[(SITE.parse().unwrap(), &bytes)],
                JOURNAL.parse().unwrap(),
            )
            .unwrap();
            if !journal {
                tx.reconcile().unwrap();
            }
            if activation != Activation::Pending {
                tx.record_activation(&tx.inspect().unwrap(), activation)
                    .unwrap();
            }
            if activation == Activation::Failed {
                assert_eq!(tx.inspect().unwrap().status, StartupStatus::Interrupted);
                startup.put("working/site/metadata.json", &prepared("edited").1);
                assert_eq!(tx.inspect().unwrap().status, StartupStatus::ExternalEdit);
            }
        }
        let probe = Arc::new(RuntimeFixture::default());
        drop(handle);
        let _controller = Coordinator::new(
            startup.managed_store().unwrap(),
            KeyId::new("example").unwrap(),
            "/api/v1",
            probe.clone(),
        )
        .unwrap();
        assert!(
            probe
                .inhibit_history
                .lock()
                .unwrap()
                .contains(&(Some("startup".to_owned()), Fault::Storage)),
            "startup did not inhibit {activation:?} for the selected revision"
        );
    }
    if let Some(profile) = std::env::var_os("RPTADV_TEST_PAIRED_API_PROFILE") {
        let case = std::env::var("RPTADV_HAL_REVIEW_CASE").expect("paired API case");
        drop(store);
        review::run_paired(&case, &fixture, Path::new(&profile));
        return;
    }
    let dir = fixture.0.join("test-pki");
    fs::create_dir(&dir).unwrap();
    assert!(
        Command::new("sh")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../peer-support/tests/https-pki.sh"
            ))
            .arg(&dir)
            .output()
            .unwrap()
            .status
            .success()
    );
    let (listener, mut inbox) = start_review_listener(&dir);
    let client = Client {
        pki: &dir,
        port: listener.local_addr().port(),
        proxy: None,
    };
    drop(store); // The provisioner releases its anchored lease before a separate service starts.
    if let Ok(case) = std::env::var("RPTADV_HAL_REVIEW_CASE") {
        review::run(&case, &fixture, &listener, &mut inbox, &client);
        return;
    }
    let runtime = Arc::new(RuntimeFixture::default());
    runtime.preview_enabled.store(true, Ordering::Release);
    runtime.observed.lock().unwrap().clock = Some(rpt_advanced_core::runtime::RuntimeClock {
        now_ms: 45,
        wall_seconds: 1_795_715_200,
        wall_subsecond_ms: 40,
        civil: None,
    });
    let status_edges = Arc::new(crate::management::status::edges::EdgeQueue::default());
    runtime.observed.lock().unwrap().status_edges = Some(Arc::clone(&status_edges));
    let app = Coordinator::new(
        fixture.managed_store().unwrap(),
        key,
        "/api/v1",
        runtime.clone(),
    )
    .unwrap();
    let done = AtomicBool::new(false);
    let (frozen_bytes, prior_path) = thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if !listener.poll(&app, &mut inbox) {
                    thread::sleep(Duration::from_millis(1));
                }
            }
        });
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release)
            }
        }
        let _stop = Stop(&done);
        let ports = "/api/v1/configuration/ports/";
        let site = "/api/v1/configuration/site/";
        let description = client.get("/api/v1/openapi.json");
        assert_eq!(description.code, 200);
        assert_eq!(description.body["openapi"], "3.1.0");
        assert_eq!(
            description.body["components"]["securitySchemes"]["service"]["type"],
            "mutualTLS"
        );
        let ops = &description.body["paths"];
        for route in rpt_advanced_core::management::routes::inventory().values() {
            let path = &ops[&route.path];
            for method in ["get", "patch", "put", "post", "delete"] {
                assert_eq!(
                    path.get(method).is_some(),
                    route.methods.contains(&method.to_uppercase().as_str()),
                    "{} {method}",
                    route.path
                );
            }
        }
        let create = &ops["/configuration/ports/"]["post"]["requestBody"]["content"]["application/hal+json"]
            ["schema"]["$ref"];
        let create_schema = client.get(create.as_str().unwrap());
        assert_eq!(
            create_schema.headers["content-type"],
            "application/schema+json"
        );
        assert!(create_schema.body["properties"]["key"].is_object());
        assert!(
            create_schema.body["properties"]["configuration"]["properties"]["inherit_from"]
                .is_object()
        );
        let site_radio = client.get("/api/v1/configuration/site/radio/");
        let radio_profile = client.get(
            site_radio.body["_links"]["profile"]["href"]
                .as_str()
                .unwrap(),
        );
        let reset_schema = client.get(
            radio_profile.body["_links"]["describedby"]["href"]
                .as_str()
                .unwrap(),
        );
        assert_eq!(reset_schema.code, 200);
        assert_eq!(
            reset_schema.body["properties"]["configuration"]["x-factory-defaults"]["duplex_mode"],
            "half"
        );
        let port_schema = client.get("/api/v1/schemas/radio/");
        assert_eq!(port_schema.code, 200);
        assert!(
            port_schema.body["properties"]["configuration"]
                .get("x-factory-defaults")
                .is_none()
        );
        let event = client.get("/api/v1/schemas/event/");
        assert!(event.body["properties"]["start"].is_object());
        assert!(event.body["properties"].get("configuration").is_none());
        assert!(client.get("/api/v1/schemas/json-patch/").body["items"]["oneOf"].is_array());
        let status_root = client.get("/api/v1/status/");
        let snapshot_link = status_root.body["_links"]["rpt:status-snapshot"]["href"]
            .as_str()
            .unwrap();
        let stream_link = status_root.body["_links"]["rpt:status-stream"]["href"]
            .as_str()
            .unwrap();
        let site_snapshot = client.get(snapshot_link);
        assert_eq!(site_snapshot.code, 200);
        assert_eq!(site_snapshot.headers["cache-control"], "no-store");
        assert_eq!(site_snapshot.body["selection"]["site"], true);
        assert!(site_snapshot.body["status"]["site"]["identity"].is_object());
        assert!(site_snapshot.body["status"].get("ports").is_none());
        assert_eq!(site_snapshot.body["complete"], true);
        let streamed = first_status_stream_frame(&client, stream_link, None);
        assert_eq!(streamed["type"], "snapshot");
        assert_eq!(streamed["seq"], "1");
        assert_eq!(streamed["boot_id"], site_snapshot.body["boot_id"]);
        for member in [
            "selection",
            "status",
            "observed_at",
            "monotonic_ms",
            "state_cursor",
        ] {
            assert_eq!(
                streamed["data"][member], site_snapshot.body[member],
                "{member}"
            );
        }

        let cursor = site_snapshot.body["state_cursor"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .unwrap();
        status_edges.mark_lost();
        let until = Instant::now() + Duration::from_secs(3);
        let recovered = loop {
            let snapshot = client.get(snapshot_link);
            if snapshot.code == 200
                && snapshot.body["state_cursor"]
                    .as_str()
                    .and_then(|value| value.parse::<u64>().ok())
                    .is_some_and(|current| current > cursor)
            {
                break snapshot;
            }
            assert!(
                Instant::now() < until,
                "status did not recover on an idle source"
            );
            thread::sleep(Duration::from_millis(25));
        };
        assert_eq!(recovered.body["status"], site_snapshot.body["status"]);
        let reconnected = first_status_stream_frame(&client, stream_link, None);
        assert_eq!(
            reconnected["data"]["state_cursor"],
            recovered.body["state_cursor"]
        );

        let boot = client.get("/api/v1/operations/");
        assert_eq!(site_snapshot.body["boot_id"], boot.body["boot_id"]);
        let upgrade = client.get(stream_link);
        assert_eq!(upgrade.code, 426);
        assert_eq!(
            upgrade.body["_links"]["rpt:status-snapshot"]["href"],
            "/api/v1/status/snapshot/?site=true"
        );
        assert_eq!(upgrade.headers["upgrade"], "websocket");
        assert_eq!(
            client.get(&format!("{snapshot_link}?topics=bogus")).code,
            400
        );
        assert_eq!(
            client
                .get(&format!(
                    "{snapshot_link}?port=361c602c-7664-4600-990d-6bd6cae4b32c"
                ))
                .code,
            404
        );
        assert!(ops["/status/stream/"]["get"]["responses"]["101"].is_object());
        assert!(ops["/status/snapshot/"]["get"]["responses"]["410"].is_object());
        let response_schema =
            ops["/status/snapshot/"]["get"]["responses"]["200"]["content"]["application/hal+json"]
                ["schema"]["$ref"]
                .as_str()
                .unwrap();
        let schema = client.get(response_schema);
        assert_eq!(schema.code, 200);
        assert_eq!(
            schema.body["properties"]["status"]["properties"]["ports"]["additionalProperties"]["properties"]
                ["radio_signals"]["type"],
            "object"
        );

        let site_radio = client.get("/api/v1/effective/site/radio/");
        assert_eq!(
            site_radio.code, 200,
            "zero-port typed radio defaults {}",
            site_radio.body
        );
        assert_eq!(
            site_radio.body["meta"]["sources"]["/duplex_mode"]["kind"],
            "built-in"
        );
        let inventory = client.get(ports);
        assert_eq!(inventory.code, 200);
        assert_eq!(inventory.body["configuration"]["members"], json!([]));
        assert!(inventory.body["_links"]["item"].is_array());
        let add = json!({"key":"../Radio Owner","configuration":{"name":"Port One","inherit_from":"site","callsign":"N0TEST","enabled":false}});
        assert_eq!(client.send("POST", ports, None, Some(&add)).code, 428);
        assert_eq!(
            client
                .send(
                    "POST",
                    ports,
                    Some(("If-Match", &client.etag(site))),
                    Some(&add)
                )
                .code,
            412
        );
        let h = client.get("/api/v1/health/");
        assert!(h.body["status"]["active_revision"].is_null());
        *runtime.contend.lock().unwrap() = Some(fixture.0.clone());
        runtime.hold.store(true, Ordering::Release);
        let created = client.edit("POST", ports, Some(&add));
        assert_eq!(created.code, 201, "{}", created.body);
        let port = &created.headers["location"];
        assert_eq!(created.body["_links"]["self"]["href"], *port);
        assert_eq!(created.body["_links"]["up"]["href"], ports);
        assert_eq!(
            client
                .get(
                    created.body["_links"]["rpt:changes"]["href"]
                        .as_str()
                        .unwrap()
                )
                .code,
            200
        );
        assert!(port.starts_with(ports) && !port.contains("Owner"));
        let pending = client.get("/api/v1/status/");
        assert_eq!(pending.code, 200);
        assert!(pending.body["status"]["active_revision"].is_null());
        assert_eq!(client.edit("POST", ports, Some(&add)).code, 409);
        runtime.confirm_pending();
        client.ready();
        let identifiers = client.get(&format!("{port}telemetry/identifiers/"));
        assert_eq!(identifiers.code, 200);
        let id_link = identifiers.body["_links"]["item"][0]["href"]
            .as_str()
            .expect("one shipped station identifier");
        let identifier = client.get(id_link);
        assert_eq!(identifier.body["key"], "station-id");
        assert_eq!(
            identifier.body["configuration"]["content"],
            "{ $node-callsign }"
        );
        // Remove the editable default before the two-member inheritance fixture.
        let messages = client.get(&format!("{port}telemetry/messages/"));
        assert_eq!(messages.body["configuration"]["members"], json!([]));
        assert_eq!(client.edit("DELETE", id_link, None).code, 202);
        client.ready();
        let port_id = port.trim_end_matches('/').rsplit('/').next().unwrap();
        for (scope, site_expected) in [
            (format!("port={port_id}"), false),
            (format!("site=true&port={port_id}&port={port_id}"), true),
        ] {
            let query = format!("?{scope}&topics=resources,meters");
            let snapshot = client.get(&format!("{snapshot_link}{query}"));
            assert_eq!(snapshot.code, 200);
            assert_eq!(snapshot.body["selection"]["site"], site_expected);
            assert_eq!(snapshot.body["selection"]["ports"], json!([port_id]));
            assert!(snapshot.body["status"]["ports"][port_id]["identity"].is_object());
            assert_eq!(snapshot.body["status"].get("site").is_some(), site_expected);
            let stream_query = format!("{stream_link}{query}&meter_hz=2");
            let page = first_status_stream_frame(&client, &stream_query, None);
            assert_eq!(page["data"]["selection"], snapshot.body["selection"]);
            assert_eq!(page["data"]["status"], snapshot.body["status"]);
        }
        live_radio_preview(
            &client,
            &runtime,
            port,
            port_id,
            &fixture.0.join("working/site/metadata.json"),
        );
        typed_profiles(&client, site, port);
        let commands = format!("{site}command/settings/");
        let warning_count = runtime.warnings.load(Ordering::Acquire);
        assert_eq!(
            client
                .edit(
                    "PUT",
                    &commands,
                    Some(&json!({"configuration":{"admin":[],"muting":false}}))
                )
                .code,
            202
        );
        client.ready();
        assert_eq!(
            client.get(&commands).body["configuration"],
            json!({"muting":false})
        );
        assert!(runtime.warnings.load(Ordering::Acquire) > warning_count);
        let details = json!({"configuration":{"muting":false,"admin":{"timing":{"timeout_ms":12345}},"regeneration":{"level_dbfs":-19}}});
        assert_eq!(client.edit("PUT", &commands, Some(&details)).code, 202);
        client.ready();
        assert_eq!(
            client.get(&commands).body["configuration"],
            details["configuration"]
        );
        let effective = client.get(&format!(
            "{}command/settings/",
            port.replace("/configuration/", "/effective/")
        ));
        assert_eq!(
            effective.body["effective"]["admin"]["timing"]["timeout_ms"],
            12345
        );
        assert_eq!(
            effective.body["effective"]["regeneration"]["level_dbfs"],
            -19
        );
        assert_eq!(effective.body["effective"]["muting"], false);
        assert!(effective.body["effective"]["mappings"].is_object());
        let changed = client.edit(
            "PATCH",
            &commands,
            Some(&json!([{"op":"replace","path":"/configuration/admin","value":null}])),
        );
        assert_eq!(changed.code, 202, "{}", changed.body);
        client.ready();
        assert!(
            client.get(&commands).body["configuration"]
                .get("admin")
                .is_none()
        );
        let site_mail = format!("{site}mailboxes/");
        let phc = "$argon2id$v=19$m=19456,t=2,p=1$c2l4dGVlbi1ieXRlLXNhbHQ$JJvcFomwgumB44bmQdOCEbN00saqrIis8c6S0WG6Kzw";
        assert_eq!(
            client
                .edit(
                    "PUT",
                    &commands,
                    Some(&json!({"configuration":{"admin":{"lock_hash":phc}}}))
                )
                .code,
            202
        );
        client.ready();
        assert_eq!(
            client.get(&commands).body["meta"]["credentials"]["lock_configured"],
            true
        );
        assert_eq!(client.edit("PATCH",&commands,Some(&json!([{"op":"replace","path":"/configuration/admin","value":[{"nested":{"lock_hash":"fixture-reserved"}}]}]))).code,422);
        let count = runtime.warnings.load(Ordering::Acquire);
        assert_eq!(
            client
                .edit(
                    "PUT",
                    &commands,
                    Some(&json!({"configuration":{"admin":[],"muting":false}}))
                )
                .code,
            202
        );
        client.ready();
        let normalized = client.get(&commands);
        assert_eq!(normalized.body["configuration"], json!({"muting":false}));
        assert_eq!(
            normalized.body["meta"]["credentials"]["lock_configured"],
            true
        );
        assert!(runtime.warnings.load(Ordering::Acquire) > count);
        let mut failures = Vec::<&str>::new();
        let sequential = json!([
          {"op":"add","path":"/configuration/admin","value":[4000]},
          {"op":"copy","from":"/configuration/admin/0","path":"/configuration/inactivity_timeout_ms"},
          {"op":"remove","path":"/configuration/admin"}]);
        let result = client.edit("PATCH", &commands, Some(&sequential));
        if result.code != 202 {
            failures.push("safe RFC 6902 intermediate array");
        } else {
            client.ready();
            let after = client.get(&commands);
            assert_eq!(
                after.body["configuration"],
                json!({"muting":false,"inactivity_timeout_ms":4000})
            );
            assert_eq!(after.body["meta"]["credentials"]["lock_configured"], true);
        }
        for insertion in [
            json!({"op":"add","path":"/configuration/admin/0/lock_hash","value":"fixture-reserved"}),
            json!({"op":"add","path":"/configuration/admin/-","value":[{"unlock_hash":"fixture-reserved"}]}),
            json!({"op":"copy","from":"/configuration/staged","path":"/configuration/admin/-"}),
        ] {
            let unsafe_sequence = json!([
                {"op":"add","path":"/configuration/staged","value":{"nested":{"lock_hash":"fixture-reserved"}}},
                {"op":"add","path":"/configuration/admin","value":[{}]},insertion,
                {"op":"remove","path":"/configuration/admin"},{"op":"remove","path":"/configuration/staged"}
            ]);
            assert_eq!(
                client.edit("PATCH", &commands, Some(&unsafe_sequence)).code,
                422
            );
        }
        let mailbox = json!({"key":"741","configuration":{"first_name":"Test","callsign":"N0TEST","pin_hash":phc}});
        let created_mail = client.edit("POST", &site_mail, Some(&mailbox));
        assert_eq!(created_mail.code, 201, "{}", created_mail.body);
        client.ready();
        let origin = &created_mail.headers["location"];
        let m = client.get(origin);
        assert_eq!(
            m.body["configuration"],
            json!({"first_name":"Test","callsign":"N0TEST"})
        );
        assert_eq!(m.body["meta"]["credentials"]["pin_configured"], true);
        assert!(!m.body.to_string().contains(phc));
        let effective_mail = format!(
            "{}mailboxes/",
            port.replace("/configuration/", "/effective/")
        );
        let item = client.get(&effective_mail).body["_links"]["item"][0]["href"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            client.get(&item).body["_links"]["rpt:source"]["href"],
            *origin
        );
        assert!(
            client.get(&format!("{port}mailboxes/")).body["_links"]["item"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let deleted = client.edit("DELETE", origin, None);
        assert_eq!(deleted.code, 202);
        for rel in ["self", "up", "rpt:changes"] {
            assert_eq!(
                client
                    .get(deleted.body["_links"][rel]["href"].as_str().unwrap())
                    .code,
                200
            );
        }
        client.ready();
        review::mailbox_plaintext_pin(&client, &fixture);
        let site_echo = format!("{site}protocol-defaults/echolink/");
        let site_proxy = format!("{site_echo}proxy/");
        assert_eq!(client.get(&site_proxy).code, 404);
        let echo_defaults =
            json!({"configuration":{"enabled":false,"callsign":"N0AUX-L","node_number":100002}});
        assert_eq!(
            client.edit("PUT", &site_echo, Some(&echo_defaults)).code,
            202
        );
        client.ready();
        let selector = fs::read(fixture.0.join("state.json")).unwrap();
        let logical = client.get(&site_proxy);
        assert_eq!(logical.body["configuration"], json!({}));
        assert!(logical.body.get("id").is_none());
        assert!(logical.body["meta"].get("credentials").is_none());
        assert_eq!(client.get(&format!("{site_proxy}credentials/")).code, 404);
        assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), selector);
        let proxy_body = json!({"configuration":{"host":"test.invalid","port":8100}});
        assert_eq!(
            client
                .send(
                    "PUT",
                    &site_proxy,
                    Some(("If-Match", &client.etag(&site_echo))),
                    Some(&proxy_body)
                )
                .code,
            412
        );
        assert_eq!(
            client
                .send(
                    "PUT",
                    &site_proxy,
                    Some(("If-Match", &logical.headers["etag"])),
                    Some(&proxy_body)
                )
                .code,
            202
        );
        client.ready();
        assert!(client.get(&site_proxy).body["id"].is_string());
        let echo = format!("{port}protocols/echolink/");
        let empty = client.get(&echo);
        assert_eq!(empty.body["configuration"]["members"], json!([]));
        runtime.reject_credentials.store(true, Ordering::Release);
        let pre = client.etag(&echo);
        let rejected=client.edit("POST",&echo,Some(&json!({"configuration":{"enabled":false,"callsign":"N0TEST-L","node_number":100001,"credentials":{"password":"rejected-example"}}})));
        assert_eq!(rejected.code, 409);
        assert_eq!(client.etag(&echo), pre);
        let account=client.edit("POST",&echo,Some(&json!({"configuration":{"enabled":false,"callsign":"N0TEST-L","node_number":100001,"credentials":{"password":"fixture-writeonly"}}})));
        assert_eq!(account.code, 201, "{}", account.body);
        client.ready();
        let account = &account.headers["location"];
        let boot_probe = client.get("/api/v1/operations/").body["boot_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let new_probe = || {
            format!(
                "/api/v1/operations/{boot_probe}/{}/",
                rptadv_peer_support::working_files::transaction::new_identity().unwrap()
            )
        };
        let probe = new_probe();
        let draft_probe = json!({"configuration":{}});
        assert_eq!(
            client
                .send(
                    "PUT",
                    &probe,
                    Some(("If-None-Match", "*")),
                    Some(&draft_probe)
                )
                .code,
            200
        );
        let probe_etag = client.etag(&probe);
        let original_ledger = fs::read(fixture.0.join("operations.json")).unwrap();
        let fixture_key =
            std::path::PathBuf::from(std::env::var_os("RPTADV_HAL_FIXTURE_KEY").unwrap());
        fs::set_permissions(&fixture_key, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&fixture_key, [27; 32]).unwrap();
        fs::set_permissions(&fixture_key, fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(
            client
                .send(
                    "PUT",
                    &new_probe(),
                    Some(("If-None-Match", "*")),
                    Some(&draft_probe)
                )
                .code,
            503
        );
        assert_eq!(
            client
                .send(
                    "PATCH",
                    &probe,
                    Some(("If-Match", &probe_etag)),
                    Some(&json!([]))
                )
                .code,
            503
        );
        assert_eq!(
            fs::read(fixture.0.join("operations.json")).unwrap(),
            original_ledger
        );
        fs::set_permissions(&fixture_key, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&fixture_key, [19; 32]).unwrap();
        fs::set_permissions(&fixture_key, fs::Permissions::from_mode(0o400)).unwrap();

        let member = client.get(account);
        assert!(!member.body.to_string().contains("fixture-writeonly"));
        let proxy = format!("{account}proxy/");
        assert_eq!(client.get(&proxy).code, 200);
        let private = format!("{account}credentials/");
        assert_eq!(client.edit("PATCH",&private,Some(&json!([{"op":"test","path":"/configuration/credentials/password","value":""}]))).code,422);
        assert_eq!(
            client
                .edit("POST", &echo, Some(&json!({"configuration":{}})))
                .code,
            409
        );
        let old = client.etag(&echo);
        assert_eq!(client.edit("DELETE", &echo, None).code, 202);
        client.ready();
        assert_eq!(client.get(account).code, 404);
        assert_eq!(
            client
                .send("DELETE", &echo, Some(("If-Match", &old)), None)
                .code,
            412
        );
        assert_eq!(
            client.get(&echo).body["configuration"]["members"],
            json!([])
        );
        let index = client.get("/api/v1/operations/");
        let boot = index.body["boot_id"].as_str().unwrap();
        let op = format!("/api/v1/operations/{boot}/{JOURNAL}/");
        let draft = json!({"configuration":{"submitted":false}});
        assert_eq!(client.send("PATCH", &op, None, Some(&json!([]))).code, 404);
        assert_eq!(
            client
                .send("PUT", &op, Some(("If-None-Match", "*")), Some(&draft))
                .code,
            200
        );
        let desired = client.etag("/api/v1/status/desired/");
        let base = client.etag(&op);
        *runtime.contend.lock().unwrap() = Some(fixture.0.clone());
        let patch = json!([{"op":"test","path":"/configuration/submitted","value":false},{"op":"add","path":"/configuration/action","value":{"action":"apply_configuration"}},{"op":"add","path":"/configuration/desired_etag","value":desired},{"op":"replace","path":"/configuration/submitted","value":true}]);
        assert_eq!(
            client
                .send("PATCH", &op, Some(("If-Match", &base)), Some(&patch))
                .code,
            200
        );
        assert_eq!(
            client
                .send("PATCH", &op, Some(("If-Match", &base)), Some(&patch))
                .code,
            200
        );
        let receipt = client.get(&op);
        assert_eq!(receipt.body["receipt"]["state"], "completed");
        let safe = client.edit(
            "PATCH",
            &op,
            Some(&json!([{"op":"test","path":"/configuration/submitted","value":true}])),
        );
        assert_eq!(safe.code, 200);
        assert_eq!(client.edit("PUT", &op, Some(&draft)).code, 409);
        runtime.install_site_owner();
        let effect = format!("/api/v1/operations/{boot}/{SITE}/");
        let active = runtime.observed().active_revision.unwrap();
        let request = json!({"configuration":{"submitted":true,"targets":[SITE],"expected_active_revision":active,"action":{"action":"set_transmit_inhibit","enabled":true,"parameter":"synthetic-private-operand"}}});
        runtime.hold_dispatch.store(true, Ordering::Release);
        let (submitted, frozen) = thread::scope(|s| {
            let run = s.spawn(|| {
                client.send("PUT", &effect, Some(("If-None-Match", "*")), Some(&request))
            });
            let timeout = Instant::now() + Duration::from_secs(6);
            while client.get(&effect).body["receipt"]["state"] != "submitted" {
                assert!(Instant::now() < timeout, "durable admission missing");
            }
            let frozen = fs::read(fixture.0.join("operations.json")).unwrap();
            runtime.hold_dispatch.store(false, Ordering::Release);
            (run.join().unwrap(), frozen)
        });
        assert_eq!(submitted.code, 200, "{}", submitted.body);
        assert_eq!(submitted.body["receipt"]["state"], "completed");
        assert!(
            runtime
                .domain
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .1
                .transmit_inhibited()
        );
        assert_eq!(
            client
                .send("PUT", &effect, Some(("If-None-Match", "*")), Some(&request))
                .code,
            200
        );
        assert_eq!(
            client
                .send(
                    "PUT",
                    &effect,
                    Some(("If-Match", &client.etag(site))),
                    Some(&request)
                )
                .code,
            412
        );
        assert_eq!(runtime.dispatched.load(Ordering::Acquire), 1);
        assert!(
            !submitted
                .body
                .to_string()
                .contains("synthetic-private-operand")
        );
        assert!(!String::from_utf8_lossy(&frozen).contains("synthetic-private-operand"));
        let mut different = request.clone();
        different["configuration"]["action"]["parameter"] = json!("other-private-operand");
        assert_eq!(client.edit("PUT", &effect, Some(&different)).code, 409);
        let uncertain = new_probe();
        runtime.fail_admission.store(true, Ordering::Release);
        assert_eq!(
            client
                .send(
                    "PUT",
                    &uncertain,
                    Some(("If-None-Match", "*")),
                    Some(&request)
                )
                .code,
            503
        );
        assert_eq!(
            client.get(&uncertain).body["receipt"]["state"],
            "indeterminate"
        );
        assert_eq!(
            client
                .send(
                    "PUT",
                    &uncertain,
                    Some(("If-None-Match", "*")),
                    Some(&request)
                )
                .body["receipt"]["state"],
            "indeterminate"
        );
        assert_eq!(runtime.dispatched.load(Ordering::Acquire), 1);
        let unrelated = new_probe();
        assert_eq!(
            client
                .send(
                    "PUT",
                    &unrelated,
                    Some(("If-None-Match", "*")),
                    Some(&draft_probe)
                )
                .code,
            200
        );
        let append = json!([{"op":"test","path":"/configuration/submitted","value":false},
           {"op":"add","path":"/configuration/targets","value":[]},
           {"op":"add","path":"/configuration/targets/-","value":SITE},
           {"op":"add","path":"/configuration/action","value":request["configuration"]["action"]},
           {"op":"add","path":"/configuration/expected_active_revision","value":active},
           {"op":"replace","path":"/configuration/submitted","value":true}]);
        let draft_etag = client.etag(&unrelated);
        for (patch, code, error) in [
            (
                json!({"op":"test","path":"/configuration/submitted","value":false}),
                400,
                "malformed",
            ),
            (
                json!([{"op":"test","path":"/configuration/submitted","value":true}]),
                409,
                "conflict",
            ),
        ] {
            let refused = client.send(
                "PATCH",
                &unrelated,
                Some(("If-Match", &draft_etag)),
                Some(&patch),
            );
            assert_eq!(refused.code, code, "{}", refused.body);
            assert_eq!(refused.body["error"], error);
            assert_eq!(client.etag(&unrelated), draft_etag);
        }
        assert_eq!(runtime.dispatched.load(Ordering::Acquire), 1);
        for _ in 0..2 {
            assert_eq!(
                client
                    .send(
                        "PATCH",
                        &unrelated,
                        Some(("If-Match", &draft_etag)),
                        Some(&append)
                    )
                    .body["receipt"]["state"],
                "completed"
            );
        }
        let completed = client.get(&unrelated);
        let mut changed_retry = append;
        changed_retry.as_array_mut().unwrap().push(json!({
            "op":"replace","path":"/configuration/action/enabled","value":false
        }));
        let refused = client.send(
            "PATCH",
            &unrelated,
            Some(("If-Match", &draft_etag)),
            Some(&changed_retry),
        );
        assert_eq!(refused.code, 409, "{}", refused.body);
        assert_eq!(refused.body["error"], "conflict");
        let retained = client.get(&unrelated);
        assert_eq!(retained.headers["etag"], completed.headers["etag"]);
        assert_eq!(retained.body, completed.body);

        let retired_alarm = new_probe();
        let acknowledge = json!({"configuration":{
            "submitted":true,
            "targets":[SITE],
            "expected_active_revision":active,
            "action":{"action":"acknowledge_alarm","name":"retired-alarm"}
        }});
        let submit = || {
            client.send(
                "PUT",
                &retired_alarm,
                Some(("If-None-Match", "*")),
                Some(&acknowledge),
            )
        };
        let rejected = submit();
        assert_eq!(rejected.code, 200, "{}", rejected.body);
        assert_eq!(
            rejected.body["receipt"],
            json!({"state":"rejected","outcomes":[{"target":SITE,"outcome":"rejected"}]})
        );
        let readback = client.get(&retired_alarm);
        assert_eq!(readback.code, 200, "{}", readback.body);
        assert_eq!(readback.body, rejected.body);
        let repeated = submit();
        assert_eq!(repeated.code, 200, "{}", repeated.body);
        assert_eq!(repeated.body, readback.body);
        assert_eq!(runtime.dispatched.load(Ordering::Acquire), 2);
        let protected = format!(
            "/api/v1/operations/{boot}/{}/",
            rptadv_peer_support::working_files::transaction::new_identity().unwrap()
        );
        let injection =
            json!({"configuration":{"action":{"action":"execute_dtmf","digits":"*87351967#"}}});
        let original = client.send(
            "PUT",
            &protected,
            Some(("If-None-Match", "*")),
            Some(&injection),
        );
        assert_eq!(original.code, 200, "{}", original.body);
        assert!(!original.body.to_string().contains("87351967"));
        let old = client.etag(&protected);
        assert_eq!(client.edit("PATCH",&protected,Some(&json!([{"op":"test","path":"/configuration/action","value":injection["configuration"]["action"]}]))).code,422);
        let replaced=client.edit("PATCH",&protected,Some(&json!([{"op":"replace","path":"/configuration/action/digits","value":"*84762310#"}])));
        assert_eq!(replaced.code, 200, "{}", replaced.body);
        assert_ne!(client.etag(&protected), old);
        assert!(!client.get(&protected).body.to_string().contains("84762310"));
        let disk = fs::read_to_string(fixture.0.join("operations.json")).unwrap();
        assert!(
            ![
                "87351967",
                "84762310",
                "synthetic-private-operand",
                "other-private-operand"
            ]
            .iter()
            .any(|v| disk.contains(v))
        );
        let cleared=client.edit("PATCH",&protected,Some(&json!([{"op":"replace","path":"/configuration/action","value":{"action":"set_transmit_inhibit","enabled":true}}])));
        assert_eq!(cleared.code, 200, "{}", cleared.body);
        let forbidden = format!("/api/v1/operations/{boot}/{STORE}/");
        let credential_action = json!({"configuration":{"submitted":false,"action":{"action":"unlock_administration","parameter":"87351967"}}});
        assert_eq!(
            client
                .send(
                    "PUT",
                    &forbidden,
                    Some(("If-None-Match", "*")),
                    Some(&credential_action)
                )
                .code,
            403
        );
        assert_eq!(client.get(&forbidden).code, 404);
        assert!(
            !fs::read_to_string(fixture.0.join("operations.json"))
                .unwrap()
                .contains("87351967")
        );
        if std::env::var_os("RPTADV_HAL_STAGED_PROXY").is_some() {
            for kind in ["nginx", "apache"] {
                let proxy = frontend::Proxy::start(
                    kind,
                    &dir,
                    listener.local_addr(),
                    "backend",
                    "localhost",
                );
                let frontend = Client {
                    pki: &dir,
                    port: proxy.port,
                    proxy: Some(&proxy),
                };
                let fresh = frontend.etag(site);
                let op = json!([{"op":"replace","path":"/configuration/name","value":kind}]);
                let result = frontend.send("PATCH", site, Some(("If-Match", &fresh)), Some(&op));
                assert_eq!(result.code, 202, "{kind} {}", result.body);
                client.ready();
                assert_eq!(client.get(site).body["configuration"]["name"], kind);
                assert_eq!(
                    frontend
                        .send("PATCH", site, Some(("If-Match", &fresh)), Some(&op))
                        .code,
                    412
                );
            }
        }
        let other = format!("/api/v1/operations/{STORE}/{JOURNAL}/");
        assert_eq!(
            client
                .send("PUT", &other, Some(("If-None-Match", "*")), Some(&draft))
                .code,
            410
        );
        let multiport = json!([{"op":"replace","path":"/configuration/multiport","value":true}]);
        assert_eq!(client.edit("PATCH", site, Some(&multiport)).code, 202);
        client.ready();
        let single = client.edit("DELETE", port, None);
        assert_eq!(single.code, 202);
        assert_eq!(single.body["_links"]["self"]["href"], ports);
        client.ready();
        let empty = client.edit("DELETE", ports, None);
        assert_eq!(empty.code, 202);
        assert_eq!(empty.body["_links"]["self"]["href"], ports);
        client.ready();
        assert_eq!(
            client.get(ports).body["configuration"]["members"],
            json!([])
        );
        let site_account = format!("{site}protocol-defaults/allstarlink/");
        assert_eq!(
            client
                .edit(
                    "PUT",
                    &site_account,
                    Some(&json!({"configuration":{"node_number":4545}}))
                )
                .code,
            202
        );
        client.ready();
        let groups = format!("{site}permanent-groups/");
        let standby = client.edit(
            "POST",
            &groups,
            Some(&json!({"key":"future","configuration":{"remote_node":["4545"]}})),
        );
        assert_eq!(
            standby.code, 201,
            "zero-port permanent defaults: {}",
            standby.body
        );
        client.ready();
        assert_eq!(
            client
                .edit("DELETE", &standby.headers["location"], None)
                .code,
            202
        );
        client.ready();
        let changed = json!({"id":SITE,"kind":"metadata","configuration":{"name":"hand-edited","inherit_from":null,"unsupported":"ignored"}});
        fixture.put("working/site/metadata.json", changed.to_string().as_bytes());
        let dirty = client.get("/api/v1/status/");
        assert_eq!(dirty.body["status"]["storage"], "external_edit");
        let apply = || {
            json!({"configuration":{
                "submitted":true, "action":{"action":"apply_configuration"},
                "desired_etag":client.etag("/api/v1/status/desired/")
            }})
        };
        let submit_apply = || {
            client.send(
                "PUT",
                &new_probe(),
                Some(("If-None-Match", "*")),
                Some(&apply()),
            )
        };
        let blocked = submit_apply();
        assert_eq!(blocked.code, 409);
        assert_eq!(blocked.body["error"], "conflict");
        let observed = dirty.body["status"]["working_fingerprint"]
            .as_str()
            .unwrap();
        assert_eq!(client.edit("PATCH",site,Some(&json!([{"op":"replace","path":"/configuration/name","value":"must-not-overwrite"}]))).code,409);
        let load_id = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
        let load = format!("/api/v1/operations/{boot}/{load_id}/");
        let do_reload = json!({"configuration":{"submitted":true,"action":{"action":"reload_configuration"},
            "desired_etag":client.etag("/api/v1/status/desired/"),"working_fingerprint":observed}});
        let reload = client.send("PUT", &load, Some(("If-None-Match", "*")), Some(&do_reload));
        assert_eq!(reload.code, 200, "{}", reload.body);
        assert_eq!(
            reload.body["receipt"]["state"], "completed",
            "{}",
            reload.body
        );
        assert_eq!(
            client.get(site).body["configuration"]["name"],
            "hand-edited"
        );
        assert!(
            client.get(site).body["configuration"]
                .get("unsupported")
                .is_none()
        );
        let prior = fs::read(fixture.0.join("working/site/metadata.json")).unwrap();
        let different = json!({"id":SITE,"kind":"metadata","configuration":{"name":"external","inherit_from":null}});
        fixture.put(
            "working/site/metadata.json",
            different.to_string().as_bytes(),
        );
        let mut stale = do_reload;
        stale["configuration"]["desired_etag"] = json!(client.etag("/api/v1/status/desired/"));
        let refused = client.send(
            "PUT",
            &new_probe(),
            Some(("If-None-Match", "*")),
            Some(&stale),
        );
        assert_eq!(refused.code, 412, "{}", refused.body);
        assert_eq!(refused.body["error"], "precondition_failed");
        let restore_id = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
        let restore = format!("/api/v1/operations/{boot}/{restore_id}/");
        let mut intent = json!({"configuration":{"submitted":true,"action":{"action":"restore_configuration"},"restore":"last_known_good",
            "desired_etag":client.etag("/api/v1/status/desired/"),"working_fingerprint":observed}});
        assert_eq!(
            client
                .send("PUT", &restore, Some(("If-None-Match", "*")), Some(&intent))
                .code,
            422
        );
        intent["configuration"]["working_fingerprint"] =
            client.get("/api/v1/status/").body["status"]["working_fingerprint"].clone();
        let restored = client.send("PUT", &restore, Some(("If-None-Match", "*")), Some(&intent));
        assert_eq!(restored.code, 422, "{}", restored.body);
        let disk: Value = serde_json::from_slice(
            &fs::read(fixture.0.join("working/site/metadata.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(disk, different);
        fixture.put("working/site/metadata.json", &prior);

        let macro_dir = fixture.0.join("working/site/command/macros");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&macro_dir)
            .unwrap();
        let late = macro_dir.join("new-late-recovery.json");
        let prior_active = runtime.observed().active_revision.unwrap();
        let attempts = runtime.adoptions.load(Ordering::Acquire);
        *runtime.late_working_edit.lock().unwrap() =
            Some((WorkingEditPoint::AfterPrepare, late.clone()));
        let rejected = submit_apply();
        assert_eq!(
            rejected.body["receipt"]["state"], "rejected",
            "{}",
            rejected.body
        );
        assert_eq!(
            client.get("/api/v1/status/desired/").body["desired_revision"],
            prior_active
        );
        assert!(late.is_file());
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), attempts);
        fs::remove_file(&late).unwrap();

        *runtime.late_working_edit.lock().unwrap() =
            Some((WorkingEditPoint::BeforeFinalInspection, late.clone()));
        let rename_site =
            |name| json!([{"op":"replace","path":"/configuration/name","value":name}]);
        let saved = client.edit(
            "PATCH",
            site,
            Some(&rename_site("saved-before-external-edit")),
        );
        assert_eq!(saved.code, 503);
        assert_eq!(saved.body["error"], "durability_unknown");
        let status = client.get("/api/v1/status/").body["status"].clone();
        assert_eq!(status["storage"], "external_edit");
        assert_eq!(status["active_revision"], prior_active);
        assert_ne!(status["desired_revision"], status["active_revision"]);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), attempts);
        assert!(late.is_file());
        fs::remove_file(&late).unwrap();
        assert_eq!(submit_apply().body["receipt"]["state"], "completed");
        client.ready();

        let prior_active = runtime.observed().active_revision.unwrap();
        let attempts = runtime.adoptions.load(Ordering::Acquire);
        runtime.remove_key.store(true, Ordering::Release);
        let save = client.edit(
            "PATCH",
            site,
            Some(&json!([{"op":"replace","path":"/configuration/name","value":"final-key-probe"}])),
        );
        let selected = client.get("/api/v1/status/desired/").body["desired_revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let readable = client.get(&commands);
        if save.code != 503
            || save.body["error"] != "durability_unknown"
            || prior_active == selected
            || runtime.adoptions.load(Ordering::Acquire) != attempts
            || !runtime
                .inhibit_history
                .lock()
                .unwrap()
                .contains(&(Some(selected.clone()), Fault::Unavailable))
            || readable.code != 200
            || readable.body["meta"]["secrets_state"] != "locked"
        {
            failures.push("post-selector save adopted or hid a locked selection");
        }
        fixture_key_available(true);
        let attempts = runtime.adoptions.load(Ordering::Acquire);
        let attempt = new_probe();
        runtime.remove_key.store(true, Ordering::Release);
        let rejected = client.send(
            "PUT",
            &attempt,
            Some(("If-None-Match", "*")),
            Some(&apply()),
        );
        if rejected.body["receipt"]["state"] != "rejected"
            || runtime.adoptions.load(Ordering::Acquire) != attempts
            || client.get(&commands).body["meta"]["secrets_state"] != "locked"
            || client.get("/api/v1/status/desired/").body["desired_revision"] != selected
        {
            failures.push("explicit apply adopted or hid a locked selection");
        }
        let blocked_apply = submit_apply();
        assert_eq!(blocked_apply.code, 503);
        assert_eq!(blocked_apply.body["error"], "unavailable");
        fixture_key_available(true);
        let working = fixture.0.join("working");
        let attempts = runtime.adoptions.load(Ordering::Acquire);
        *runtime.damage_working.lock().unwrap() = Some(working.clone());
        let failed = client.send(
            "PUT",
            &new_probe(),
            Some(("If-None-Match", "*")),
            Some(&apply()),
        );
        if failed.body["receipt"]["state"] != "rejected"
            || runtime.adoptions.load(Ordering::Acquire) != attempts
            || !runtime
                .inhibit_history
                .lock()
                .unwrap()
                .contains(&(Some(selected.clone()), Fault::Storage))
            || client.get("/api/v1/status/storage/").body["storage"] != "storage_fault"
            || client.get(&commands).code != 200
        {
            failures.push("explicit apply adopted or hid an unsafe working tree");
        }
        let blocked_save = client.edit("PATCH", site, Some(&rename_site("unsafe-working")));
        assert_eq!(blocked_save.code, 503);
        assert_eq!(blocked_save.body["error"], "storage_fault");
        let blocked_apply = submit_apply();
        assert_eq!(blocked_apply.code, 503);
        assert_eq!(blocked_apply.body["error"], "storage_fault");
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), attempts);
        fs::rename(working.with_file_name("test-held-working"), &working).unwrap();
        let recovered = client.send(
            "PUT",
            &new_probe(),
            Some(("If-None-Match", "*")),
            Some(&apply()),
        );
        assert_eq!(
            recovered.body["receipt"]["state"], "completed",
            "{failures:?} {:?}",
            recovered.body
        );
        client.ready();

        let edit_probe = || {
            client.send(
                "PATCH",
                &probe,
                Some(("If-Match", &probe_etag)),
                Some(&json!([{"op":"add","path":"/configuration/action","value":{"action":"reload_configuration"}}])),
            )
        };
        let before = client.get(&probe);
        let assert_draft_blocked = || {
            let refused = edit_probe();
            assert_eq!(refused.code, 503, "{}", refused.body);
            assert_eq!(refused.body["error"], "storage_fault");
            let retained = client.get(&probe);
            assert_eq!(retained.code, 200);
            assert_eq!(retained.headers["etag"], probe_etag);
            assert_eq!(retained.body, before.body);
        };
        let state = fixture.0.join("state.json");
        let selected = StatePointer::decode(&fs::read(&state).unwrap())
            .unwrap()
            .value;
        let manifest = fixture
            .0
            .join("manifests")
            .join(format!("{}.json", selected.desired.manifest.as_str()));
        let held_manifest = fixture.0.join("test-held-draft-manifest");
        fs::rename(&manifest, &held_manifest).unwrap();
        assert_draft_blocked();
        fs::rename(held_manifest, manifest).unwrap();

        runtime.hold.store(true, Ordering::Release);
        let saved = client.edit("PATCH", site, Some(&rename_site("bookkeeping-retry")));
        assert_eq!(saved.code, 202, "{}", saved.body);
        let held = fixture.0.join("test-held-selector");
        fs::rename(&state, &held).unwrap();
        let revision = runtime.confirm_pending();
        assert_eq!(saved.body["desired_revision"], revision);
        let until = Instant::now() + Duration::from_secs(5);
        let inhibited = loop {
            if runtime
                .inhibit_history
                .lock()
                .unwrap()
                .contains(&(Some(revision.clone()), Fault::DurabilityUnknown))
            {
                break true;
            }
            if Instant::now() >= until {
                break false;
            }
            thread::sleep(Duration::from_millis(2));
        };
        fs::rename(&held, &state).unwrap();
        assert!(
            inhibited,
            "failed bookkeeping did not inhibit the observed revision"
        );
        let status = client.get("/api/v1/status/").body["status"].clone();
        assert_eq!(status["storage"], "storage_fault");
        assert_eq!(status["historical_activation"], "pending");
        assert_eq!(status["desired_revision"], revision);
        assert_eq!(status["active_revision"], revision);
        assert_draft_blocked();

        let reload = json!({"configuration":{
            "submitted":true, "action":{"action":"reload_configuration"},
            "desired_etag":client.etag("/api/v1/status/desired/"),
            "working_fingerprint":status["working_fingerprint"]
        }});
        let refused = client.send(
            "PUT",
            &new_probe(),
            Some(("If-None-Match", "*")),
            Some(&reload),
        );
        assert_eq!(refused.code, 503);
        assert_eq!(refused.body["error"], "storage_fault");
        let command = json!({"configuration":{
            "submitted":true, "targets":[SITE], "expected_active_revision":revision,
            "action":{"action":"set_transmit_inhibit","enabled":true}
        }});
        let refused = client.send(
            "PUT",
            &new_probe(),
            Some(("If-None-Match", "*")),
            Some(&command),
        );
        assert_eq!(refused.code, 503);
        assert_eq!(refused.body["error"], "unavailable");
        assert_eq!(submit_apply().body["receipt"]["state"], "completed");
        client.ready();
        assert_eq!(
            client.get("/api/v1/status/storage/").body["storage"],
            "ready"
        );

        let edited = edit_probe();
        assert_eq!(edited.code, 200, "{}", edited.body);
        assert_eq!(edited.body["receipt"]["state"], "draft");
        assert_eq!(
            edited.body["configuration"]["action"]["action"],
            "reload_configuration"
        );
        assert_eq!(client.get(&probe).body, edited.body);

        let previous = runtime.observed().active_revision.unwrap();
        let before = runtime.inhibits.load(Ordering::Acquire);
        runtime.rollback.store(true, Ordering::Release);
        let failed = client.edit(
            "PATCH",
            site,
            Some(&json!([{"op":"replace","path":"/configuration/name","value":"failed-at-owner"}])),
        );
        assert_eq!(failed.code, 202);
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let status = client.get("/api/v1/status/").body["status"].clone();
            if status["historical_activation"] == "failed" {
                assert_eq!(status["active_revision"], previous);
                assert_eq!(status["last_known_good"], previous);
                assert_eq!(status["desired_revision"], failed.body["desired_revision"]);
                break;
            }
            assert!(Instant::now() < until, "rollback not observed");
        }
        assert_eq!(runtime.inhibits.load(Ordering::Acquire), before);
        let active_before = runtime.observed().active_revision;
        let attempts = runtime.adoptions.load(Ordering::Acquire);
        let desired_before = client.get("/api/v1/status/desired/").body["desired_revision"].clone();
        let uncertain = new_probe();
        let body = json!({"configuration":{"submitted":true,"action":{"action":"reload_configuration"},
            "desired_etag":client.etag("/api/v1/status/desired/"),"working_fingerprint":client.get("/api/v1/status/storage/").body["working_fingerprint"]}});
        runtime.fail_selector.store(true, Ordering::Release);
        let receipt = client.send("PUT", &uncertain, Some(("If-None-Match", "*")), Some(&body));
        let notifications = runtime.inhibit_history.lock().unwrap().clone();
        let desired_now = client.get("/api/v1/status/desired/").body["desired_revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let retried = client.send("PUT", &uncertain, Some(("If-None-Match", "*")), Some(&body));
        if receipt.body["receipt"]["state"] != "indeterminate"
            || receipt.body != retried.body
            || desired_before == desired_now
            || !notifications.contains(&(Some(desired_now.clone()), Fault::DurabilityUnknown))
            || runtime.adoptions.load(Ordering::Acquire) != attempts
            || runtime.observed().active_revision != active_before
            || client.get("/api/v1/status/desired/").body["desired_revision"] != desired_now
        {
            failures
                .push("missing revision-specific inhibit after uncertain recovery selector rename");
        }
        let blocked = submit_apply();
        assert_eq!(blocked.code, 409);
        assert_eq!(blocked.body["error"], "conflict");
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), attempts);
        assert!(failures.is_empty(), "{failures:?}");
        (frozen, effect)
    });
    drop(app);
    // Model a power loss after effect dispatch but before outcome publication by restoring
    // the actual durable bytes captured while that dispatch was held.
    fixture.put("operations.json", &frozen_bytes);
    let restarted = Coordinator::new(
        fixture.managed_store().unwrap(),
        KeyId::new("missing-test-key").unwrap(),
        "/api/v1",
        runtime.clone(),
    )
    .unwrap();
    done.store(false, Ordering::Release);
    thread::scope(|s| {
        s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if !listener.poll(&restarted, &mut inbox) {
                    thread::sleep(Duration::from_millis(1));
                }
            }
        });
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release)
            }
        }
        let _stop = Stop(&done);
        let locked = client.get("/api/v1/status/storage/");
        assert_eq!(locked.body["secrets_state"], "locked");
        let command = "/api/v1/configuration/site/command/settings/";
        let readable = client.get(command);
        assert_eq!(readable.code, 200);
        assert_eq!(readable.body["meta"]["secrets_state"], "locked");
        assert!(
            readable.body["meta"]["credentials"]
                .as_object()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            client
                .edit(
                    "PUT",
                    command,
                    Some(&json!({"configuration":{"muting":true}}))
                )
                .code,
            503
        );
        let ledger_epoch = client.get("/api/v1/operations/");
        let key_draft = format!(
            "/api/v1/operations/{}/{SITE}/",
            ledger_epoch.body["boot_id"].as_str().unwrap()
        );
        assert_eq!(
            client
                .send(
                    "PUT",
                    &key_draft,
                    Some(("If-None-Match", "*")),
                    Some(&json!({"configuration":{}}))
                )
                .code,
            503
        );
        let historical = client.get(&prior_path);
        assert_eq!(historical.body["receipt"]["state"], "indeterminate");
        let retry = json!({"configuration":historical.body["configuration"]});
        assert_eq!(
            client
                .send(
                    "PUT",
                    &prior_path,
                    Some(("If-None-Match", "*")),
                    Some(&retry)
                )
                .code,
            410
        );
        assert_eq!(runtime.dispatched.load(Ordering::Acquire), 2);
        let before = runtime.inhibits.load(Ordering::Acquire);
        fixture.put("state.json", b"corrupted");
        assert_eq!(
            client.get("/api/v1/status/storage/").body["storage"],
            "storage_fault"
        );
        assert!(runtime.inhibits.load(Ordering::Acquire) > before);
    });
}

//! Management handoff into the serialized product control and physical owners.
use super::{
    Adoption, Diagnostic, Effect, Fault, Observed, OperationOwner, PreparedConfiguration,
    ProfileInputs, Runtime,
};
use crate::{
    commissioning::{Input, Interface, PortHardware, Reading, Selection, Settings},
    configuration_private::{Credentials, RetainedCredential},
    host::RadioTicket,
    lifecycle::Engine,
};
use rpt_advanced_core::{
    command_language::{Invocation, PreparedAction},
    config::resources::{
        candidate::{ResourceBinding, ResourceId, ResourceKind},
        generation::RuntimeConfiguration,
        profiles::{credentials::CredentialSlot, radio::RadioPortProfile},
    },
    runtime::RuntimeError,
};
use rptadv_peer_support::sealed_records::SecretBytes;
use std::{collections::BTreeMap, sync::Arc};

/// The private inputs actually selected by the typed site and attached port owners.
#[derive(Default)]
pub(crate) struct AccountCredentials(BTreeMap<(ResourceId, CredentialSlot), RetainedCredential>);

impl AccountCredentials {
    #[cfg(test)]
    pub(crate) fn fixture(rows: &[(ResourceId, CredentialSlot, ResourceId, &[u8])]) -> Self {
        Self(
            rows.iter()
                .map(|&(owner, slot, version, bytes)| {
                    (
                        (owner, slot),
                        RetainedCredential::fixture(owner, version, bytes),
                    )
                })
                .collect(),
        )
    }

    fn bind(
        configuration: &RuntimeConfiguration,
        final_graph: &Credentials,
    ) -> Result<Self, Fault> {
        let mut retained = BTreeMap::new();
        let mut select = |binding: ResourceBinding, slot: CredentialSlot| {
            if let Some(value) = final_graph.retain(binding.id, slot) {
                retained.insert((binding.id, slot), value);
                true
            } else {
                false
            }
        };
        // A site protocol default cannot open a network participant. A real registered
        // instance selects its own final account, even when the store inherits its bytes.
        for (_, port) in configuration
            .protocols
            .ports()
            .filter(|(_, p)| p.metadata.enabled)
        {
            if let Some(account) = &port.allstarlink {
                select(account.binding, CredentialSlot::AllStarLink);
            }
            if let Some(account) = &port.echolink
                && account.settings.enabled
            {
                select(account.binding, CredentialSlot::Directory);
                if let Some(proxy) = port.echolink_proxy {
                    select(proxy, CredentialSlot::Proxy);
                }
            }
            if let Some(account) = &port.phone_patch {
                select(account.binding, CredentialSlot::Phone);
            }
        }
        for (owner, scope) in &configuration.scopes {
            if let Some(command) = configuration
                .registry
                .binding(*owner, ResourceKind::Command)
            {
                select(command, CredentialSlot::Unlock);
                select(command, CredentialSlot::Lock);
            }
            for mailbox in scope.mailboxes.effective.values() {
                if !select(mailbox.binding, CredentialSlot::Pin) {
                    return Err(Fault::Unavailable);
                }
            }
        }
        Ok(Self(retained))
    }

    pub(crate) fn get(&self, owner: ResourceId, slot: CredentialSlot) -> Option<&SecretBytes> {
        self.0
            .get(&(owner, slot))
            .map(|credential| credential.bytes.as_ref())
    }

    pub(crate) fn matches_selection(&self, next: &Self) -> bool {
        self.0.len() == next.0.len()
            && self
                .0
                .keys()
                .all(|&(owner, slot)| self.unchanged(next, owner, slot))
    }

    pub(crate) fn version(&self, owner: ResourceId, slot: CredentialSlot) -> Option<ResourceId> {
        self.0.get(&(owner, slot)).map(RetainedCredential::version)
    }

    pub(crate) fn unchanged(&self, next: &Self, owner: ResourceId, slot: CredentialSlot) -> bool {
        let key = (owner, slot);
        match (self.0.get(&key), next.0.get(&key)) {
            (Some(old), Some(new)) => old.same_version(new),
            (None, None) => true,
            _ => false,
        }
    }
}

/// Bounded candidate whose immutable provider boxes stay on serialized control.
pub(crate) struct Prepared {
    pub(crate) revision: String,
    pub(crate) configuration: Arc<RuntimeConfiguration>,
    pub(crate) inputs: Arc<ProfileInputs>,
    pub(crate) fault_epoch: u64,
    pub(crate) radio: RadioTicket,
    pub(crate) site: crate::lifecycle::PreparedSite,
    pub(crate) credentials: Option<Arc<AccountCredentials>>,
}

/// The existing process control owner supplies actual adoption, inhibition and receipts.
pub(crate) struct NativeRuntime {
    engine: Arc<Engine>,
    #[cfg(test)]
    pub(crate) final_inspection_fixture: std::sync::Mutex<Option<fn()>>,
}
impl NativeRuntime {
    pub(crate) fn new(engine: Arc<Engine>) -> Self {
        Self {
            engine,
            #[cfg(test)]
            final_inspection_fixture: Default::default(),
        }
    }

    fn await_commissioning_retirement<T>(
        &self,
        attempt: impl Fn() -> Result<T, RuntimeError>,
    ) -> Result<T, Fault> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match attempt() {
                Err(RuntimeError::Busy) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                result => return result.map_err(fault),
            }
        }
    }

    fn poll_preview(
        &self,
        ticket: &crate::host::preview::PreviewTicket,
        reverse: bool,
        require_permit: Option<&str>,
    ) -> Result<crate::host::preview::Progress, RuntimeError> {
        use crate::host::preview::Progress;
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if require_permit.is_some_and(|r| !self.engine.permits_modular_save(r)) {
                return Err(RuntimeError::Busy);
            }
            let ticket = ticket.clone();
            match self
                .engine
                .run(move |host| host.poll_radio_preview(&ticket, reverse))?
            {
                Progress::Pending if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Progress::Pending => return Err(RuntimeError::Busy),
                settled => return Ok(settled),
            }
        }
    }

    fn finish_preview(
        &self,
        ticket: &crate::host::preview::PreviewTicket,
        require_permit: Option<&str>,
    ) -> Result<(), Fault> {
        use crate::host::preview::Progress;
        match self.poll_preview(ticket, false, require_permit) {
            Ok(Progress::Complete) => Ok(()),
            Ok(Progress::Handoff) => Err(Fault::Invalid),
            failed => {
                // A failed begin or finish may already have published one half.
                // Release the pending owner only when its exact reversal completes.
                if !matches!(
                    self.poll_preview(ticket, true, None),
                    Ok(Progress::Complete)
                ) {
                    self.inhibit_uncertain(require_permit, Fault::Unavailable);
                    return Err(Fault::Unavailable);
                }
                Err(failed.err().map_or(Fault::Unavailable, fault))
            }
        }
    }
}

impl Runtime for NativeRuntime {
    type Prepared = Prepared;

    fn user_activity(&self) -> Option<crate::media::ActivityGuard> {
        Some(self.engine.media_activity.begin())
    }

    fn supports_commissioning(&self) -> bool {
        self.engine.commissioning_supports_native()
    }

    fn commissioning_inventory(&self) -> Result<Vec<Interface>, Fault> {
        self.engine.commissioning_inventory_native().map_err(fault)
    }

    fn commissioning_bind(&self, selection: &Selection) -> Result<PortHardware, Fault> {
        self.engine
            .commissioning_bind_native(selection.clone())
            .map_err(fault)
    }

    fn commissioning_open(
        &self,
        id: ResourceId,
        hardware: &PortHardware,
        settings: &Settings,
        revision: &str,
        profile: &RadioPortProfile,
    ) -> Result<Reading, Fault> {
        let opened = self.await_commissioning_retirement(|| {
            self.engine.commissioning_open_native(
                id,
                hardware.clone(),
                settings.clone(),
                profile.clone(),
                revision.to_owned(),
            )
        });
        if opened.is_err() {
            let _ = self.commissioning_close(id);
        }
        opened
    }

    fn commissioning_snapshot(&self, id: ResourceId) -> Result<Reading, Fault> {
        self.engine.commissioning_snapshot_native(id).map_err(fault)
    }

    fn commissioning_sa818_devices(&self) -> Vec<String> {
        self.engine.commissioning_sa818_devices_native()
    }

    fn commissioning_read_sa818(
        &self,
        id: ResourceId,
        device: &str,
    ) -> Result<crate::commissioning_sa818::Channel, Fault> {
        self.await_commissioning_retirement(|| {
            self.engine
                .commissioning_check_sa818_native(id, device.to_owned())
        })?;
        crate::commissioning_sa818::read(device).map_err(fault)
    }

    fn commissioning_program_sa818(
        &self,
        id: ResourceId,
        channel: &crate::commissioning_sa818::Channel,
    ) -> Result<Reading, Fault> {
        let idle = self
            .engine
            .commissioning_prepare_sa818_native(id, channel.device.clone())
            .map_err(fault)?;
        crate::commissioning_sa818::program(channel).map_err(fault)?;
        Ok(idle)
    }

    fn commissioning_input(
        &self,
        id: ResourceId,
        input: Input,
        profile: Option<&RadioPortProfile>,
    ) -> Result<Reading, Fault> {
        self.engine
            .commissioning_input_native(id, input, profile.cloned())
            .map_err(fault)
    }

    fn commissioning_finish(&self, id: ResourceId) -> Result<PortHardware, Fault> {
        self.await_commissioning_retirement(|| self.engine.commissioning_finish_native(id))
    }

    fn commissioning_close(&self, id: ResourceId) -> Result<(), Fault> {
        self.await_commissioning_retirement(|| self.engine.commissioning_close_native(id))
    }
    #[cfg(test)]
    fn before_final_inspection(&self) {
        if let Some(checkpoint) = self.final_inspection_fixture.lock().unwrap().take() {
            checkpoint();
        }
    }

    fn prepare(
        &self,
        candidate: &PreparedConfiguration,
        revision: &str,
    ) -> Result<Prepared, Fault> {
        let configuration = Arc::clone(candidate.runtime());
        let epoch = self.engine.fault_epoch();
        let radio = self
            .engine
            .prepare_radio_plans(Arc::clone(&configuration))
            .map_err(fault)?;
        let token = radio.clone();
        let domain = configuration.clone();
        let clock = self.engine.clock();
        self.engine
            .run(move |host| host.prepare_core(&token, domain, clock))
            .map_err(fault)?;
        let site = self
            .engine
            .prepare_modular_sites(&configuration, &radio)
            .map_err(fault)?;
        Ok(Prepared {
            revision: revision.to_owned(),
            configuration,
            fault_epoch: epoch,
            inputs: Arc::clone(candidate.inputs()),
            radio,
            site,
            credentials: None,
        })
    }

    fn prepare_credentials(
        &self,
        prepared: &mut Prepared,
        final_graph: &Credentials,
    ) -> Result<(), Fault> {
        let graph = AccountCredentials::bind(&prepared.configuration, final_graph)?;
        let ticket = prepared.radio.clone();
        let configuration = Arc::clone(&prepared.configuration);
        prepared.credentials = Some(
            self.engine
                .run(move |host| host.bind_core_credentials(&ticket, &configuration, graph))
                .map_err(fault)?,
        );
        Ok(())
    }

    fn permits_save(&self, revision: &str) -> bool {
        self.engine.permits_modular_save(revision)
    }

    fn adopt(&self, prepared: Prepared) -> Adoption {
        // Only the physical/control owner can report a confirmed rollback.
        // A provider error by itself cannot establish that the old generation resumed.
        self.engine.adopt_modular(prepared)
    }

    fn inhibit_uncertain(&self, _revision: Option<&str>, cause: Fault) {
        self.engine.inhibit_modular();
        self.engine
            .management_diagnostic(Diagnostic::Inhibited(cause));
    }

    fn diagnostic(&self, event: Diagnostic) {
        self.engine.management_diagnostic(event);
    }

    fn observed(&self) -> Observed {
        self.engine.modular_observed()
    }

    fn operation_owner(
        &self,
        target: ResourceId,
        revision: &str,
        action: &PreparedAction,
    ) -> Result<OperationOwner, Fault> {
        self.engine.command_owner(target, revision, action)
    }

    fn maintenance(&self, grant: Arc<super::maintenance::Grant>, intent: Invocation) -> Effect {
        self.engine.dispatch_maintenance(grant, intent)
    }
    fn supports_speech_model_uploads(&self) -> bool {
        super::speech_voices::installed_upload_support()
    }
    fn verify_speech_model(
        &self,
        model: &std::path::Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), Fault> {
        let media = self
            .engine
            .run(|host| Ok(host.media.clone()))
            .map_err(|_| Fault::Unavailable)?;
        super::speech_voices::probe(&media, model, cancelled)
    }

    fn supports_radio_preview(&self) -> bool {
        self.engine.supports_radio_preview()
    }

    fn apply_radio_preview(
        &self,
        port: ResourceId,
        expected_revision: &str,
        owner_generation: u64,
        configuration: Option<&PreparedConfiguration>,
    ) -> Result<(), Fault> {
        if configuration.is_some() && !self.engine.permits_modular_save(expected_revision) {
            return Err(Fault::Conflict);
        }
        let domain = configuration.map(|candidate| Arc::clone(candidate.runtime()));
        let revision = expected_revision.to_owned();
        let ticket = self
            .engine
            .run(move |host| {
                host.begin_radio_preview(port, revision, owner_generation, domain.as_deref())
            })
            .map_err(|error| match error {
                RuntimeError::Rejected => Fault::Invalid,
                RuntimeError::MissingNode | RuntimeError::Busy => Fault::Conflict,
                other => fault(other),
            })?;
        let Some(ticket) = ticket else { return Ok(()) };
        self.finish_preview(
            &ticket,
            configuration.is_some().then_some(expected_revision),
        )
    }

    fn recover_radio_previews(&self) -> Result<(), Fault> {
        use crate::host::preview::Progress;
        while let Some((ticket, reverse)) = self
            .engine
            .run(|host| host.next_preview_recovery())
            .map_err(|error| {
                if matches!(error, RuntimeError::Restore) {
                    self.inhibit_uncertain(None, Fault::Unavailable);
                }
                fault(error)
            })?
        {
            if reverse {
                if !matches!(
                    self.poll_preview(&ticket, true, None),
                    Ok(Progress::Complete)
                ) {
                    // Keep the same native proof for the next explicit recovery attempt.
                    self.inhibit_uncertain(None, Fault::Unavailable);
                    return Err(Fault::Unavailable);
                }
            } else {
                self.finish_preview(&ticket, None)?;
            }
        }
        Ok(())
    }

    fn clear_maintenance(&self, grant: Arc<super::maintenance::Grant>) -> Result<(), Fault> {
        self.engine
            .run(move |host| {
                host.clear_maintenance(&grant)
                    .map_err(|_| RuntimeError::Unavailable)
            })
            .map_err(fault)
    }
    fn dispatch(&self, revision: &str, invocation: Invocation) -> Effect {
        self.engine.dispatch_registered(revision, invocation)
    }
}

fn fault(error: RuntimeError) -> Fault {
    match error {
        RuntimeError::Busy => Fault::Conflict,
        RuntimeError::Config(_) => Fault::Invalid,
        _ => Fault::Unavailable,
    }
}

#[test]
fn native_management_distinguishes_invalid_configuration_from_unavailable_hardware() {
    use rpt_advanced_core::config::ConfigError;

    assert_eq!(fault(RuntimeError::Busy), Fault::Conflict);
    assert_eq!(
        fault(RuntimeError::Config(ConfigError::Structure {
            section: "radio".into(),
            message: "invalid radio settings".into(),
        })),
        Fault::Invalid,
    );
    assert_eq!(fault(RuntimeError::Preparation), Fault::Unavailable);
}

#[test]
fn commissioning_serial_commands_fail_after_the_native_owner_retires() {
    use crate::{
        commissioning_sa818::{Bandwidth, Channel},
        fixture::{self, station},
        lifecycle::tests::{fixture_engine, fixture_stop},
    };
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(fixture_stop(), 0);
    // SAFETY: the linked fixture descriptors and their callbacks are static.
    let engine = unsafe {
        fixture_engine(
            station::prepare(&[], &[]),
            fixture::host_descriptor(),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let runtime = NativeRuntime::new(engine);
    let retired = station::LOCAL.parse().unwrap();
    runtime.commissioning_close(retired).unwrap();
    let channel = Channel {
        device: "/dev/serial/by-id/fixture".into(),
        rx_hz: 446_125_000,
        offset_hz: 0,
        bandwidth: Bandwidth::Narrow,
        squelch: 4,
        tx_tone: "0000".into(),
        rx_tone: "0000".into(),
    };
    assert_eq!(
        runtime.commissioning_read_sa818(retired, &channel.device),
        Err(Fault::Unavailable)
    );
    assert!(matches!(
        runtime.commissioning_program_sa818(retired, &channel),
        Err(Fault::Unavailable)
    ));
    assert_eq!(fixture_stop(), 0);
}

#[test]
fn commissioning_native_retirement_times_out_when_the_revision_stays_superseded() {
    use crate::{
        commissioning::Capabilities,
        fixture::{self, station},
        lifecycle::tests::{fixture_engine, fixture_stop},
    };
    use serde_json::json;
    use std::sync::atomic::Ordering;

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(fixture_stop(), 0);
    let port = station::LOCAL.parse().unwrap();
    let prepared = station::prepare(
        &[(station::LOCAL, "fixture", json!({"enabled":false}))],
        &[(
            station::LOCAL,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    let profile = prepared.runtime().radio.port(port).unwrap().clone();
    // SAFETY: the fixture's immutable descriptors remain live throughout the Engine.
    let engine = unsafe {
        fixture_engine(
            prepared,
            fixture::host_descriptor(),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let runtime = NativeRuntime::new(engine);
    let revision = runtime.observed().active_revision.unwrap();
    let stale = format!("{revision}-superseded");
    let hardware = PortHardware {
        selected: Interface {
            id: "usb".into(),
            label: "Fixture radio".into(),
            available: true,
            device_identifier: "usb".into(),
            serial: None,
            location: None,
            audio: None,
            capabilities: Capabilities::default(),
            control_pins: Vec::new(),
            usb_identity: None,
            presets: Vec::new(),
            recommended_preset: None,
            selected_preset: None,
            control_note: None,
        },
        interface: Default::default(),
        sa818_restore: None,
    };
    let opens = fixture::RADIO_OPENS.load(Ordering::Acquire);
    assert!(matches!(
        runtime.commissioning_open(port, &hardware, &Settings::default(), &stale, &profile),
        Err(Fault::Conflict)
    ));
    assert_eq!(
        runtime.observed().active_revision.as_deref(),
        Some(revision.as_str())
    );
    assert_eq!(fixture::RADIO_OPENS.load(Ordering::Acquire), opens);
    assert_eq!(fixture_stop(), 0);
}

#[test]
fn stopping_the_radio_aborts_an_admitted_preview_before_its_first_native_update() {
    use crate::{
        fixture::{
            self,
            station::{self, LOCAL},
        },
        lifecycle::{self, tests::fixture_stop},
    };
    use serde_json::json;
    use std::{
        ffi::c_void,
        sync::atomic::{AtomicBool, Ordering},
    };
    static REFUSE_PLAN: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn prepare(
        context: *mut c_void,
        request: *const crate::abi::rptadv_station_request_v1,
        plan: *mut *mut c_void,
    ) -> i32 {
        if REFUSE_PLAN.swap(false, Ordering::AcqRel) {
            return -1;
        }
        // SAFETY: forward the synchronous station binding request to the unchanged fixture.
        unsafe { (station::BINDING.0.prepare.unwrap())(context, request, plan) }
    }

    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(fixture_stop(), 0);
    lifecycle::SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let configuration = |gain: i32| {
        station::prepare(
            &[(LOCAL, "1000", json!({}))],
            &[
                (
                    LOCAL,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (
                    LOCAL,
                    ResourceKind::RxAudio,
                    "",
                    json!({"output_gain_db":gain}),
                ),
            ],
        )
    };
    let mut binding = station::BINDING.0;
    binding.prepare = Some(prepare);
    // SAFETY: the fixture exports a complete, static, immutable descriptor.
    let mut table = unsafe { *fixture::host_descriptor() };
    table.station_binding = Box::leak(Box::new(binding));
    // SAFETY: both complete fixture tables and their callbacks have process lifetime.
    let engine = unsafe {
        lifecycle::tests::fixture_engine(
            configuration(0),
            Box::leak(Box::new(table)),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let runtime = NativeRuntime::new(Arc::clone(&engine));
    let port = LOCAL.parse().unwrap();
    let observed = runtime.observed();
    let revision = observed.active_revision.unwrap();
    let generation = observed.owners[&port];
    assert!(runtime.permits_save(&revision));
    let candidate = configuration(-6);
    // A provider can decline to prepare a changed, otherwise valid station plan.
    let opens = fixture::RADIO_OPENS.load(Ordering::Acquire);
    REFUSE_PLAN.store(true, Ordering::Release);
    assert_eq!(
        runtime.apply_radio_preview(port, &revision, generation, Some(&candidate)),
        Err(Fault::Unavailable)
    );
    assert!(!REFUSE_PLAN.load(Ordering::Acquire));
    assert_eq!(runtime.observed().owners[&port], generation);
    assert!(runtime.permits_save(&revision));
    assert_eq!(fixture::RADIO_OPENS.load(Ordering::Acquire), opens);
    // No partial preview needs reversal. The same edit can now acquire a ticket.
    runtime.recover_radio_previews().unwrap();
    let domain = Arc::clone(candidate.runtime());
    let basis = revision.clone();
    let (ticket, work) = engine
        .run(move |host| {
            let ticket = host
                .begin_radio_preview(port, basis, generation, Some(&domain))?
                .unwrap();
            Ok((ticket, host.runtime.node(LOCAL).unwrap().work().unwrap()))
        })
        .unwrap();
    // A retained preview cannot act on a replacement selected revision.
    let selected = engine
        .run(|host| Ok(host.fixture_preview_revision(None)))
        .unwrap();
    assert_eq!(selected.as_deref(), Some(revision.as_str()));
    assert_eq!(runtime.recover_radio_previews(), Err(Fault::Unavailable));
    assert_eq!(fixture::RADIO_OPENS.load(Ordering::Acquire), opens);
    engine
        .run(move |host| {
            assert!(host.fixture_preview_revision(selected).is_none());
            Ok(())
        })
        .unwrap();

    assert_eq!(lifecycle::rptadv_product_stop(), -1);
    assert!(!runtime.permits_save(&revision));
    assert_eq!(
        runtime.poll_preview(&ticket, false, Some(&revision)),
        Err(RuntimeError::Busy)
    );
    assert_eq!(
        runtime.apply_radio_preview(port, &revision, generation, Some(&candidate)),
        Err(Fault::Conflict)
    );
    assert_eq!(fixture::RADIO_OPENS.load(Ordering::Acquire), opens);
    drop((ticket, work));
    assert_eq!(fixture_stop(), 0);
}

#[cfg(test)]
mod account_binding_tests {
    use super::*;
    use crate::fixture::station::{self, LOCAL, SITE};
    use serde_json::json;

    #[test]
    fn credential_selection_changes_when_the_owner_changes() {
        let port = LOCAL.parse().unwrap();
        let site = SITE.parse().unwrap();
        let version = "746c9b42-0ea6-4b68-bfd4-061d52804d92".parse().unwrap();
        let slot = CredentialSlot::Unlock;
        let selected = AccountCredentials::fixture(&[(port, slot, version, b"fixture")]);
        let reopened = AccountCredentials::fixture(&[(port, slot, version, b"fixture")]);
        let inherited = AccountCredentials::fixture(&[(site, slot, version, b"fixture")]);

        assert!(selected.matches_selection(&reopened));
        assert!(!selected.matches_selection(&inherited));
        assert!(!inherited.unchanged(&selected, port, slot));
    }

    #[test]
    fn optional_echo_proxy_and_required_mailbox_pin_have_distinct_binding_rules() {
        let port = LOCAL.parse().unwrap();
        let echo = station::prepare(
            &[(LOCAL, "1000", json!({}))],
            &[(
                LOCAL,
                ResourceKind::Echolink,
                "",
                json!({
                    "enabled":true, "node_number":123456, "callsign":"N0TEST"
                }),
            )],
        );
        let profiles = echo.runtime().protocols.port(port).unwrap();
        assert!(profiles.echolink.as_ref().unwrap().settings.enabled);
        assert!(profiles.echolink_proxy.is_none());
        assert!(
            AccountCredentials::bind(echo.runtime(), &Credentials::default())
                .unwrap()
                .0
                .is_empty()
        );

        let mailbox = station::prepare(
            &[(LOCAL, "1000", json!({}))],
            &[(
                SITE,
                ResourceKind::Mailbox,
                "2742",
                json!({
                    "first_name":"Fixture", "callsign":"N0TEST"
                }),
            )],
        );
        assert!(matches!(
            AccountCredentials::bind(mailbox.runtime(), &Credentials::default()),
            Err(Fault::Unavailable)
        ));
    }
}

//! EchoLink's share of the existing radio adoption journal.
use super::Host;
use crate::{abi, management::native::AccountCredentials, services::HostServices};
use rpt_advanced_core::{
    config::{
        EchoLinkSettings, EchoLinkTransport,
        resources::{
            candidate::ResourceId,
            generation::RuntimeConfiguration,
            profiles::{JitterTiming, credentials::CredentialSlot},
        },
    },
    runtime::RuntimeError,
};
use std::{collections::BTreeMap, num::NonZeroU64, ptr};

#[derive(Clone, PartialEq)]
struct Selected {
    id: ResourceId,
    version: ResourceId,
    proxy: Option<(ResourceId, ResourceId)>,
    label: u64,
    settings: EchoLinkSettings,
    jitter: JitterTiming,
}
impl Selected {
    fn same_binding(&self, next: &Self) -> bool {
        self.id == next.id
            && self.version == next.version
            && self.settings.callsign == next.settings.callsign
            && self.settings.node_number == next.settings.node_number
            && self.settings.transport == next.settings.transport
            && self.proxy == next.proxy
            && match self.settings.transport {
                EchoLinkTransport::Direct => {
                    self.settings.bind_address == next.settings.bind_address
                        && self.settings.audio_port == next.settings.audio_port
                }
                EchoLinkTransport::Proxy => {
                    self.settings.proxy_host == next.settings.proxy_host
                        && self.settings.proxy_port == next.settings.proxy_port
                }
            }
    }
    fn stage(
        &self,
        host: HostServices,
        attempt: NonZeroU64,
        station: ResourceId,
        credentials: &AccountCredentials,
        role: u32,
    ) -> Result<(), RuntimeError> {
        if credentials.version(self.id, CredentialSlot::Directory) != Some(self.version) {
            return Err(RuntimeError::Preparation);
        }
        let secret = credentials
            .get(self.id, CredentialSlot::Directory)
            .ok_or(RuntimeError::Preparation)?;
        let (proxy_version, proxy_password) = match self.proxy {
            Some((id, version)) => {
                if credentials.version(id, CredentialSlot::Proxy) != Some(version) {
                    return Err(RuntimeError::Preparation);
                }
                let password = credentials
                    .get(id, CredentialSlot::Proxy)
                    .ok_or(RuntimeError::Preparation)?;
                (
                    *version.uuid().as_bytes(),
                    super::asl::span(password.expose_bytes()),
                )
            }
            None => (
                [0; 16],
                abi::rptadv_peer_bytes_v1 {
                    data: ptr::null(),
                    length: 0,
                },
            ),
        };
        let row = host
            .echo_provider()
            .map_err(|_| RuntimeError::Preparation)?
            .row
            .unwrap();
        let code = crate::echo_configuration::visit_account(
            &self.label.to_string(),
            &self.settings,
            |config| {
                let input = abi::rptadv_managed_echo_row_v1 {
                    struct_size: size_of::<abi::rptadv_managed_echo_row_v1>() as u32,
                    abi_version: 1,
                    station_uuid: *station.uuid().as_bytes(),
                    account_uuid: *self.id.uuid().as_bytes(),
                    credential_version: *self.version.uuid().as_bytes(),
                    local_label: self.label,
                    minimum_ms: self.jitter.minimum_ms,
                    initial_ms: self.jitter.initial_ms,
                    maximum_ms: self.jitter.maximum_ms,
                    role,
                    settings: ptr::from_ref(config).cast(),
                    directory_password: super::asl::span(secret.expose_bytes()),
                    proxy_credential_version: proxy_version,
                    proxy_password,
                    receive_silence_timeout_ms: self.settings.receive_silence_timeout_ms,
                };
                unsafe { row(host.context(), attempt.get(), &input) }
            },
        );
        (code == 0).then_some(()).ok_or(RuntimeError::Preparation)
    }
}

type Selection = BTreeMap<ResourceId, Selected>;
struct Stage {
    attempt: NonZeroU64,
    next: Selection,
    started: bool,
    applied: bool,
    published: bool,
    reversed: bool,
    finished: bool,
}
#[derive(Default)]
pub(super) struct Participant {
    active: Selection,
    staged: Option<Stage>,
    basis: u64,
    label: u64,
    retiring: Vec<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}
impl Participant {
    pub(super) fn observations(&self) -> impl Iterator<Item = (ResourceId, ResourceId, u64)> + '_ {
        self.active
            .iter()
            .map(|(port, row)| (*port, row.id, row.label))
    }
    pub(super) fn accepts(&self, local: &str) -> bool {
        let Ok(id) = local.parse::<ResourceId>() else {
            return false;
        };
        self.active.get(&id).is_some_and(|old| {
            self.staged
                .as_ref()
                .is_none_or(|s| !s.started || s.next.get(&id) == Some(old))
        })
    }
    pub(super) fn prepare(
        &mut self,
        host: HostServices,
        attempt: NonZeroU64,
        domain: &RuntimeConfiguration,
        credentials: &AccountCredentials,
        prior: Option<&AccountCredentials>,
    ) -> Result<(), RuntimeError> {
        if self.staged.is_some() {
            return Err(RuntimeError::Busy);
        }
        if attempt.get() > (u64::MAX - 1) / 2 {
            return Err(RuntimeError::Preparation);
        }
        let mut next = Selection::new();
        for (station, port) in domain.protocols.ports().filter(|(_, p)| p.metadata.enabled) {
            let Some(profile) = port.echolink.as_ref().filter(|p| p.settings.enabled) else {
                continue;
            };
            let id = profile.binding.id;
            let version = credentials
                .version(id, CredentialSlot::Directory)
                .ok_or(RuntimeError::Preparation)?;
            let mut settings = profile.settings.clone();
            let proxy = match settings.transport {
                EchoLinkTransport::Direct => {
                    settings.proxy_host.clear();
                    settings.proxy_port = 0;
                    None
                }
                EchoLinkTransport::Proxy => {
                    let proxy_id = port.echolink_proxy.ok_or(RuntimeError::Preparation)?.id;
                    let proxy_version = credentials
                        .version(proxy_id, CredentialSlot::Proxy)
                        .ok_or(RuntimeError::Preparation)?;
                    Some((proxy_id, proxy_version))
                }
            };
            let mut selected = Selected {
                id,
                version,
                proxy,
                settings,
                jitter: profile.jitter.timing(),
                label: 0,
            };
            selected.label = if let Some(old) = self
                .active
                .get(&station)
                .filter(|old| old.same_binding(&selected))
            {
                old.label
            } else {
                self.label = self.label.checked_add(1).ok_or(RuntimeError::Preparation)?;
                self.label
            };
            next.insert(station, selected);
        }
        if next == self.active {
            return Ok(());
        }
        let group = host
            .echo_provider()
            .map_err(|_| RuntimeError::Preparation)?;
        if unsafe { group.begin.unwrap()(host.context(), self.basis, attempt.get()) } != 0 {
            return Err(RuntimeError::Preparation);
        }
        self.staged = Some(Stage {
            attempt,
            next,
            started: false,
            applied: false,
            published: false,
            reversed: false,
            finished: false,
        });
        let next = &self.staged.as_ref().unwrap().next;
        for (station, old) in &self.active {
            if next.get(station).is_none_or(|new| !old.same_binding(new)) {
                old.stage(
                    host,
                    attempt,
                    *station,
                    prior.ok_or(RuntimeError::Preparation)?,
                    3,
                )?;
            }
        }
        for (station, row) in next {
            let role = match self.active.get(station) {
                Some(old) if old == row => continue,
                Some(old) if old.same_binding(row) => 2,
                Some(_) => 4,
                None => 1,
            };
            row.stage(host, attempt, *station, credentials, role)?;
        }
        Ok(())
    }
    fn step(
        &mut self,
        host: HostServices,
        attempt: NonZeroU64,
        phase: u32,
    ) -> Result<bool, RuntimeError> {
        let Some(s) = &mut self.staged else {
            return Ok(true);
        };
        if s.attempt != attempt {
            return Err(RuntimeError::Rejected);
        }
        let done = match phase {
            1 => &mut s.applied,
            2 => &mut s.published,
            3 => &mut s.reversed,
            4 => &mut s.finished,
            _ => return Err(RuntimeError::Rejected),
        };
        if *done {
            return Ok(true);
        }
        let group = host.echo_provider().map_err(|_| RuntimeError::Device)?;
        match unsafe { group.step.unwrap()(host.context(), attempt.get(), phase) } {
            0 => {
                *done = true;
                Ok(true)
            }
            1 => Ok(false),
            _ => Err(RuntimeError::Device),
        }
    }
    pub(super) fn release(&mut self, attempt: NonZeroU64) -> Result<(), RuntimeError> {
        if let Some(s) = &self.staged {
            if s.attempt != attempt || !s.finished {
                return Err(RuntimeError::Rejected);
            }
            let s = self.staged.take().unwrap();
            if s.published && !s.reversed {
                self.active = s.next;
                self.basis = attempt.get();
            }
        }
        Ok(())
    }
    pub(super) fn abandon(
        &mut self,
        host: HostServices,
        attempt: NonZeroU64,
    ) -> Result<bool, RuntimeError> {
        if !self.step(host, attempt, 4)? {
            return Ok(false);
        }
        self.release(attempt)?;
        Ok(true)
    }
    pub(super) fn stop(&self, host: HostServices) -> bool {
        host.echo_provider().map_or(
            self.staged.is_none() && self.active.is_empty(),
            |ops| unsafe { ops.shutdown.unwrap()(host.context()) == 0 },
        )
    }
}
impl Host {
    pub(crate) fn step_network_accounts(
        &mut self,
        attempt: NonZeroU64,
        phase: u32,
    ) -> Result<bool, RuntimeError> {
        if phase == 1 {
            if let Some(stage) = &mut self.echo.staged {
                if stage.attempt != attempt {
                    return Err(RuntimeError::Rejected);
                }
                if !stage.started {
                    // Only displaced native bindings lose QSOs. Live policy exchanges retain their serial media owners.
                    for peer in &self.peers {
                        if peer.control.text_origin().protocol
                            != rpt_advanced_core::link::ProtocolId::EchoLink as u32
                        {
                            continue;
                        }
                        let id = peer.station_id();
                        if self.echo.active.get(&id).is_some_and(|old| {
                            stage.next.get(&id).is_none_or(|new| !old.same_binding(new))
                        }) {
                            self.echo.retiring.push(peer.control.request_retirement());
                        }
                    }
                    stage.started = true;
                }
            }
            if !self.echo.retiring.is_empty() {
                self.peer_io.reap();
                self.echo.retiring.retain(|p| self.peer_io.owns_session(p));
                if !self.echo.retiring.is_empty() {
                    return Ok(false);
                }
            }
        }
        if phase == 3 {
            if !self.echo.step(self.services, attempt, phase)? {
                return Ok(false);
            }
            return self.step_asl(attempt, phase);
        }
        if !self.step_asl(attempt, phase)? {
            return Ok(false);
        }
        self.echo.step(self.services, attempt, phase)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixture::{echo, station},
        link::session::tests::peer_table,
        management::PreparedConfiguration,
    };
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use rptadv_peer_support::echolink::abi::AccountConfig;
    use serde_json::json;
    use std::{ffi::c_void, sync::Mutex};

    #[derive(Default)]
    struct ProviderTrace {
        begins: Vec<(u64, u64)>,
        rows: Vec<(u64, u32, [u8; 16])>,
        proxy_credentials: Vec<([u8; 16], usize)>,
        policies: Vec<[u32; 2]>,
        steps: Vec<(u64, u32)>,
        asl_steps: Vec<u32>,
        refuse_begin: bool,
        refuse_row: bool,
        step_response: i32,
        asl_step_response: i32,
        shutdown_response: i32,
        shutdowns: Vec<i32>,
    }

    unsafe extern "C" fn begin(context: *mut c_void, basis: u64, attempt: u64) -> i32 {
        // This table is used only with the live, test-owned ProviderTrace.
        let trace = unsafe { &*context.cast::<Mutex<ProviderTrace>>() };
        let mut trace = trace.lock().unwrap_or_else(|error| error.into_inner());
        trace.begins.push((basis, attempt));
        if std::mem::take(&mut trace.refuse_begin) {
            -1
        } else {
            0
        }
    }

    unsafe extern "C" fn row(
        context: *mut c_void,
        attempt: u64,
        row: *const abi::rptadv_managed_echo_row_v1,
    ) -> i32 {
        let result = unsafe { echo::PROVIDER.row.unwrap()(context, attempt, row) };
        if result == 0 {
            let row = unsafe { &*row };
            // SAFETY: the participant lends the complete borrowed configuration for this call.
            let settings = unsafe { &*row.settings.cast::<AccountConfig>() };
            let trace = unsafe { &*context.cast::<Mutex<ProviderTrace>>() };
            let mut trace = trace.lock().unwrap_or_else(|error| error.into_inner());
            trace.rows.push((attempt, row.role, row.station_uuid));
            trace
                .proxy_credentials
                .push((row.proxy_credential_version, row.proxy_password.length));
            trace
                .policies
                .push([settings.policy.announcement, settings.policy.telemetry]);
            if std::mem::take(&mut trace.refuse_row) {
                return -1;
            }
        }
        result
    }

    unsafe extern "C" fn step(context: *mut c_void, attempt: u64, phase: u32) -> i32 {
        let trace = unsafe { &*context.cast::<Mutex<ProviderTrace>>() };
        let mut trace = trace.lock().unwrap_or_else(|error| error.into_inner());
        trace.steps.push((attempt, phase));
        std::mem::take(&mut trace.step_response)
    }

    unsafe extern "C" fn shutdown(context: *mut c_void) -> i32 {
        // SAFETY: Host retains the same fixture context until shutdown completes.
        let trace = unsafe { &*context.cast::<Mutex<ProviderTrace>>() };
        let mut trace = trace.lock().unwrap_or_else(|error| error.into_inner());
        let response = std::mem::take(&mut trace.shutdown_response);
        trace.shutdowns.push(response);
        response
    }

    unsafe extern "C" fn asl_step(context: *mut c_void, token: *mut c_void, phase: u32) -> i32 {
        // SAFETY: both test providers share the live ProviderTrace.
        let trace = unsafe { &*context.cast::<Mutex<ProviderTrace>>() };
        let response = {
            let mut trace = trace.lock().unwrap_or_else(|error| error.into_inner());
            trace.asl_steps.push(phase);
            std::mem::take(&mut trace.asl_step_response)
        };
        if response != 0 {
            return response;
        }
        // SAFETY: the fixture owns and consumes its original prepared token.
        unsafe { crate::fixture::asl::PROVIDER.step.unwrap()(context, token, phase) }
    }

    fn configuration(replace: bool, transport: &str) -> PreparedConfiguration {
        use station::{LOCAL, SECOND_LOCAL};
        let owners = [
            (LOCAL, "1000", json!({})),
            (SECOND_LOCAL, "1001", json!({})),
        ];
        let mut resources = vec![
            (
                LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                SECOND_LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb2"}}),
            ),
            (
                SECOND_LOCAL,
                ResourceKind::Echolink,
                "",
                json!({
                    "enabled":true,"callsign":"N1CALL-R","node_number":123457,
                    "audio_port":6200,"telemetry":"on"
                }),
            ),
        ];
        if replace {
            // Keep the second account's registry identity, then allocate a new first account.
            resources.push((LOCAL, ResourceKind::TxAudio, "", json!({})));
        }
        resources.push((
            LOCAL,
            ResourceKind::Echolink,
            "",
            json!({
                "enabled":true,"callsign":"N0CALL-R","node_number":123456,
                "announcement":"both","telemetry":if replace { "follow" } else { "off" },
                "transport":transport
            }),
        ));
        if transport == "proxy" {
            resources.push((
                LOCAL,
                ResourceKind::EcholinkProxy,
                "",
                json!({"host":"127.0.0.1","port":8100}),
            ));
        }
        station::prepare(&owners, &resources)
    }

    fn credentials(domain: &RuntimeConfiguration) -> AccountCredentials {
        let version = "dddddddd-dddd-4ddd-8ddd-dddddddddddd".parse().unwrap();
        let rows: Vec<_> = domain
            .protocols
            .ports()
            .map(|(_, port)| {
                (
                    port.echolink.as_ref().unwrap().binding.id,
                    CredentialSlot::Directory,
                    version,
                    b"fixture".as_slice(),
                )
            })
            .collect();
        AccountCredentials::fixture(&rows)
    }

    #[test]
    fn transport_change_requires_a_new_binding_for_the_same_account() {
        let direct = configuration(false, "direct");
        let domain = direct.runtime();
        let (_, port) = domain
            .protocols
            .ports()
            .find(|(_, port)| port.echolink.is_some())
            .unwrap();
        let profile = port.echolink.as_ref().unwrap();
        let version = "dddddddd-dddd-4ddd-8ddd-dddddddddddd".parse().unwrap();
        let old = Selected {
            id: profile.binding.id,
            version,
            proxy: None,
            label: 1,
            settings: profile.settings.clone(),
            jitter: profile.jitter.timing(),
        };
        assert!(old.same_binding(&old));
        let mut next = old.clone();
        next.settings.transport = EchoLinkTransport::Proxy;
        next.proxy = Some((
            "cccccccc-cccc-4ccc-8ccc-cccccccccccc".parse().unwrap(),
            version,
        ));
        next.settings.proxy_host = "127.0.0.1".into();
        next.settings.proxy_port = 8100;
        assert!(!old.same_binding(&next));
        assert!(!next.same_binding(&old));
    }

    #[test]
    fn proxy_rotation_retires_with_the_old_secret_and_publishes_only_the_new_binding() {
        let trace = Mutex::new(ProviderTrace::default());
        let provider = abi::rptadv_managed_echo_provider_v2 {
            begin: Some(begin),
            row: Some(row),
            step: Some(step),
            ..echo::PROVIDER
        };
        let mut table = peer_table(true, true, true);
        table.context = ptr::from_ref(&trace).cast_mut().cast();
        table.managed_echo_provider = &provider;
        // SAFETY: the provider, table and trace outlive every synchronous call.
        let services = unsafe { HostServices::open(&table) }.unwrap();
        let prepared = configuration(false, "proxy");
        let domain = prepared.runtime();
        let local = station::LOCAL.parse().unwrap();
        let proxy = domain
            .protocols
            .port(local)
            .unwrap()
            .echolink_proxy
            .unwrap()
            .id;
        let initial: ResourceId = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".parse().unwrap();
        let rotated: ResourceId = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
        let secrets = |version, password: &[u8]| {
            let mut rows: Vec<_> = domain
                .protocols
                .ports()
                .map(|(_, port)| {
                    (
                        port.echolink.as_ref().unwrap().binding.id,
                        CredentialSlot::Directory,
                        "dddddddd-dddd-4ddd-8ddd-dddddddddddd".parse().unwrap(),
                        b"fixture".as_slice(),
                    )
                })
                .collect();
            rows.push((proxy, CredentialSlot::Proxy, version, password));
            AccountCredentials::fixture(&rows)
        };
        let prior = secrets(initial, b"first");
        let next = secrets(rotated, b"second");
        let id = |n| NonZeroU64::new(n).unwrap();
        let publish = |owner: &mut Participant, attempt| {
            for phase in [1, 2, 4] {
                assert_eq!(owner.step(services, attempt, phase), Ok(true));
            }
            owner.release(attempt).unwrap();
        };
        let mut owner = Participant::default();
        owner
            .prepare(services, id(1), domain, &prior, None)
            .unwrap();
        publish(&mut owner, id(1));
        let old = owner.active[&local].clone();
        assert_eq!(old.proxy, Some((proxy, initial)));
        let mut moved = old.clone();
        moved.settings.proxy_host = "127.0.0.2".into();
        assert!(!old.same_binding(&moved));
        moved.settings.proxy_host = old.settings.proxy_host.clone();
        moved.settings.proxy_port += 1;
        assert!(!old.same_binding(&moved));
        owner
            .prepare(services, id(2), domain, &prior, Some(&prior))
            .unwrap();
        assert!(owner.staged.is_none());
        assert_eq!(owner.active[&local].label, old.label);

        // Retirement cannot borrow the candidate credential for the old account.
        assert_eq!(
            owner.prepare(services, id(3), domain, &next, Some(&next)),
            Err(RuntimeError::Preparation)
        );
        assert_eq!(owner.abandon(services, id(3)), Ok(true));
        assert_eq!(owner.active[&local].label, old.label);
        owner
            .prepare(services, id(4), domain, &next, Some(&prior))
            .unwrap();
        publish(&mut owner, id(4));
        assert_ne!(owner.active[&local].label, old.label);
        assert_eq!(owner.active[&local].proxy, Some((proxy, rotated)));
        let trace = trace.lock().unwrap();
        assert_eq!(
            trace.proxy_credentials,
            [
                (*initial.uuid().as_bytes(), 5),
                ([0; 16], 0),
                (*initial.uuid().as_bytes(), 5),
                (*rotated.uuid().as_bytes(), 6),
            ]
        );
        assert_eq!(trace.rows[2], (4, 3, *local.uuid().as_bytes()));
        assert_eq!(trace.rows[3], (4, 4, *local.uuid().as_bytes()));
    }

    #[test]
    fn network_account_coordinator_rejects_stale_apply_and_awaits_echo_reverse() {
        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let trace = Mutex::new(ProviderTrace::default());
        let echo = abi::rptadv_managed_echo_provider_v2 {
            begin: Some(begin),
            row: Some(row),
            step: Some(step),
            shutdown: Some(shutdown),
            ..echo::PROVIDER
        };
        let asl = abi::rptadv_asl_provider_v2 {
            step: Some(asl_step),
            ..crate::fixture::asl::PROVIDER
        };
        let mut table = peer_table(true, true, true);
        table.context = ptr::from_ref(&trace).cast_mut().cast();
        table.managed_echo_provider = &echo;
        table.asl_provider = &asl;
        // SAFETY: both provider tables and their shared trace outlive Host.
        let services = unsafe { HostServices::open(&table) }.unwrap();
        let media = crate::media::text::tests::preparer(Default::default());
        let mut host = Host::management_only(
            media,
            services,
            std::time::Instant::now(),
            rpt_advanced_core::runtime::Runtime::idle(),
        )
        .unwrap();
        let local = station::LOCAL;
        let candidate = station::prepare(
            &[(local, "1000", json!({}))],
            &[
                (
                    local,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (
                    local,
                    ResourceKind::Echolink,
                    "",
                    json!({"enabled":true,"callsign":"N0CALL-R","node_number":123456}),
                ),
                (
                    local,
                    ResourceKind::Allstarlink,
                    "",
                    json!({"enabled":true,"node_number":1000,"lookup_method":"file"}),
                ),
            ],
        );
        let domain = candidate.runtime();
        let credentials = credentials(domain);
        let prepare = |host: &mut Host, attempt| {
            host.asl
                .prepare(services, attempt, domain, &credentials)
                .unwrap();
            host.echo
                .prepare(services, attempt, domain, &credentials, None)
                .unwrap();
        };
        let retired = NonZeroU64::MIN;
        prepare(&mut host, retired);
        for phase in [1, 3, 4] {
            assert_eq!(host.step_network_accounts(retired, phase), Ok(true));
        }
        host.finish_asl_selection(retired).unwrap();
        {
            let mut trace = trace.lock().unwrap();
            trace.steps.clear();
            trace.asl_steps.clear();
        }

        let current = NonZeroU64::new(2).unwrap();
        prepare(&mut host, current);
        assert_eq!(
            host.step_network_accounts(current, 0),
            Err(RuntimeError::Rejected)
        );
        assert_eq!(
            host.step_network_accounts(retired, 1),
            Err(RuntimeError::Rejected)
        );
        assert!(host.asl.dormant(current));
        assert!(!host.echo.staged.as_ref().unwrap().started);
        assert!(trace.lock().unwrap().steps.is_empty());
        assert!(trace.lock().unwrap().asl_steps.is_empty());

        trace.lock().unwrap().asl_step_response = 1;
        assert_eq!(host.step_network_accounts(current, 1), Ok(false));
        assert!(trace.lock().unwrap().steps.is_empty());
        assert!(host.echo.observations().next().is_none());
        assert_eq!(host.step_network_accounts(current, 1), Ok(true));
        trace.lock().unwrap().step_response = 1;
        assert_eq!(host.step_network_accounts(current, 3), Ok(false));
        assert_eq!(trace.lock().unwrap().asl_steps, [1, 1]);
        assert_eq!(host.step_network_accounts(current, 3), Ok(true));
        assert_eq!(host.step_network_accounts(current, 4), Ok(true));
        host.finish_asl_selection(current).unwrap();
        assert!(host.asl.observations().next().is_none());
        assert!(host.echo.observations().next().is_none());

        {
            let trace = trace.lock().unwrap();
            assert_eq!(trace.steps, [(2, 1), (2, 3), (2, 3), (2, 4)]);
            assert_eq!(trace.asl_steps, [1, 1, 3, 4]);
        }

        let committed = NonZeroU64::new(3).unwrap();
        let port = local.parse().unwrap();
        let account = domain
            .protocols
            .port(port)
            .unwrap()
            .echolink
            .as_ref()
            .unwrap()
            .binding
            .id;
        prepare(&mut host, committed);
        for phase in [1, 2, 4] {
            assert_eq!(host.step_network_accounts(committed, phase), Ok(true));
        }
        assert!(!host.status_selection().contains_key(&(port, account)));
        host.finish_asl_selection(committed).unwrap();
        assert!(matches!(
            host.status_selection().get(&(port, account)),
            Some(crate::host::status::Account::Echo { label }) if *label > 0
        ));
        // A new, still-prepared replacement must retire without becoming the live account.
        let incumbent: Vec<_> = host.echo.observations().collect();
        let replacement = configuration(false, "direct");
        let replacement_credentials = self::credentials(replacement.runtime());
        let pending = NonZeroU64::new(4).unwrap();
        host.echo
            .prepare(
                services,
                pending,
                replacement.runtime(),
                &replacement_credentials,
                Some(&credentials),
            )
            .unwrap();
        assert!(host.asl.observations().next().is_some());
        trace.lock().unwrap().shutdown_response = 1;
        assert_eq!(
            host.poll_stop(20),
            Err("AllStarLink account retirement has not completed")
        );
        assert!(trace.lock().unwrap().shutdowns.is_empty());

        assert_eq!(host.poll_stop(20), Err("EchoLink owner has not shut down"));
        assert_eq!(trace.lock().unwrap().shutdowns, [1]);
        assert_eq!(host.echo.staged.as_ref().unwrap().attempt, pending);
        assert_eq!(host.echo.observations().collect::<Vec<_>>(), incumbent);

        assert!(host.fixture_stop(20));
        let trace = trace.lock().unwrap();
        assert_eq!(&trace.shutdowns[..2], [1, 0]);
        assert!(trace.shutdowns[1..].iter().all(|result| *result == 0));
        assert!(
            !trace
                .steps
                .iter()
                .any(|&(attempt, _)| attempt == pending.get())
        );
    }

    #[test]
    fn echo_membership_retains_unchanged_accounts_across_refusal_reverse_and_replay() {
        let trace = Mutex::new(ProviderTrace::default());
        let provider = abi::rptadv_managed_echo_provider_v2 {
            begin: Some(begin),
            row: Some(row),
            step: Some(step),
            ..echo::PROVIDER
        };
        let mut table = peer_table(true, true, true);
        table.context = ptr::from_ref(&trace).cast_mut().cast();
        table.managed_echo_provider = &provider;
        // The fixture table, provider and context outlive all synchronous participant calls.
        let services = unsafe { HostServices::open(&table) }.unwrap();
        let first = configuration(false, "direct");
        let replacement = configuration(true, "direct");
        let prior = credentials(first.runtime());
        let next = credentials(replacement.runtime());
        let local: ResourceId = station::LOCAL.parse().unwrap();
        let second: ResourceId = station::SECOND_LOCAL.parse().unwrap();
        let attempt = |id| NonZeroU64::new(id).unwrap();
        let mut echo = Participant::default();
        assert_eq!(
            echo.prepare(services, attempt(u64::MAX), first.runtime(), &prior, None),
            Err(RuntimeError::Preparation)
        );
        assert!(trace.lock().unwrap().begins.is_empty());
        echo.prepare(services, attempt(1), first.runtime(), &prior, None)
            .unwrap();
        assert!(!echo.accepts(station::LOCAL));
        assert!(!echo.accepts(station::SECOND_LOCAL));
        assert_eq!(
            echo.prepare(
                services,
                attempt(2),
                replacement.runtime(),
                &next,
                Some(&prior)
            ),
            Err(RuntimeError::Busy)
        );
        assert_eq!(
            echo.step(services, attempt(2), 1),
            Err(RuntimeError::Rejected)
        );
        assert_eq!(echo.release(attempt(2)), Err(RuntimeError::Rejected));
        assert_eq!(echo.release(attempt(1)), Err(RuntimeError::Rejected));
        assert_eq!(
            echo.step(services, attempt(1), 0),
            Err(RuntimeError::Rejected)
        );
        for phase in [1, 2, 4] {
            assert_eq!(echo.step(services, attempt(1), phase), Ok(true));
        }
        assert!(echo.observations().next().is_none());
        echo.release(attempt(1)).unwrap();
        let incumbent: Vec<_> = echo.observations().collect();
        assert_eq!(incumbent.len(), 2);
        assert!(echo.accepts(station::LOCAL) && echo.accepts(station::SECOND_LOCAL));
        assert!(!echo.accepts("1000"));

        let proxy = configuration(false, "proxy");
        let profile = proxy
            .runtime()
            .protocols
            .port(local)
            .unwrap()
            .echolink
            .as_ref()
            .unwrap();
        assert!(profile.settings.enabled);
        assert_eq!(profile.settings.transport, EchoLinkTransport::Proxy);
        assert_eq!(
            echo.prepare(
                services,
                attempt(2),
                proxy.runtime(),
                &credentials(proxy.runtime()),
                Some(&prior),
            ),
            Err(RuntimeError::Preparation)
        );
        assert!(echo.staged.is_none());
        assert_eq!(echo.observations().collect::<Vec<_>>(), incumbent);

        let prepare = |echo: &mut Participant, id| {
            echo.prepare(
                services,
                attempt(id),
                replacement.runtime(),
                &next,
                Some(&prior),
            )
        };
        trace.lock().unwrap().refuse_begin = true;
        assert_eq!(prepare(&mut echo, 2), Err(RuntimeError::Preparation));
        assert_eq!(echo.observations().collect::<Vec<_>>(), incumbent);
        prepare(&mut echo, 2).unwrap();
        assert!(echo.accepts(station::LOCAL) && echo.accepts(station::SECOND_LOCAL));
        assert_eq!(echo.observations().collect::<Vec<_>>(), incumbent);
        trace.lock().unwrap().step_response = -1;
        assert_eq!(
            echo.step(services, attempt(2), 1),
            Err(RuntimeError::Device)
        );
        for phase in [3, 4] {
            assert_eq!(echo.step(services, attempt(2), phase), Ok(true));
        }
        echo.release(attempt(2)).unwrap();
        assert_eq!(echo.observations().collect::<Vec<_>>(), incumbent);

        prepare(&mut echo, 3).unwrap();
        assert_eq!(echo.step(services, attempt(3), 1), Ok(true));
        assert_eq!(echo.step(services, attempt(3), 2), Ok(true));
        trace.lock().unwrap().step_response = 1;
        assert_eq!(echo.step(services, attempt(3), 3), Ok(false));
        assert_eq!(echo.release(attempt(3)), Err(RuntimeError::Rejected));
        assert_eq!(echo.step(services, attempt(3), 3), Ok(true));
        assert_eq!(echo.step(services, attempt(3), 4), Ok(true));
        echo.release(attempt(3)).unwrap();
        assert_eq!(echo.observations().collect::<Vec<_>>(), incumbent);

        prepare(&mut echo, 4).unwrap();
        for phase in [1, 2, 4] {
            assert_eq!(echo.step(services, attempt(4), phase), Ok(true));
        }
        assert_eq!(echo.step(services, attempt(4), 4), Ok(true));
        echo.release(attempt(4)).unwrap();
        let confirmed: Vec<_> = echo.observations().collect();
        assert_eq!(confirmed.len(), 2);
        assert_ne!(confirmed[0].1, incumbent[0].1);
        assert_ne!(confirmed[0].2, incumbent[0].2);
        assert_eq!(confirmed[1], incumbent[1]);
        assert!(echo.accepts(station::LOCAL) && echo.accepts(station::SECOND_LOCAL));

        // An abandoned replacement must leave both incumbents eligible while
        // the provider finishes releasing the dormant candidate and afterward.
        echo.prepare(services, attempt(5), first.runtime(), &prior, Some(&next))
            .unwrap();
        trace.lock().unwrap().step_response = 1;
        for finished in [false, true] {
            assert_eq!(echo.abandon(services, attempt(5)), Ok(finished));
            assert!(echo.accepts(station::LOCAL) && echo.accepts(station::SECOND_LOCAL));
            assert_eq!(echo.observations().collect::<Vec<_>>(), confirmed);
        }

        // A provider may refuse a retiring row after opening its staged group.
        // Abandon must release that group without changing either incumbent.
        trace.lock().unwrap().refuse_row = true;
        assert_eq!(
            echo.prepare(services, attempt(6), first.runtime(), &prior, Some(&next)),
            Err(RuntimeError::Preparation)
        );
        assert_eq!(echo.release(attempt(6)), Err(RuntimeError::Rejected));
        assert_eq!(echo.abandon(services, attempt(6)), Ok(true));
        assert_eq!(echo.observations().collect::<Vec<_>>(), confirmed);

        // A transcript for an older credential version cannot stage the
        // incumbent row. The registered selection must survive the refusal.
        let stale_version = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee".parse().unwrap();
        let stale = AccountCredentials::fixture(&[(
            confirmed[0].1,
            CredentialSlot::Directory,
            stale_version,
            b"fixture",
        )]);
        assert_eq!(
            echo.prepare(services, attempt(7), first.runtime(), &prior, Some(&stale)),
            Err(RuntimeError::Preparation)
        );
        assert_eq!(echo.abandon(services, attempt(7)), Ok(true));
        assert_eq!(echo.observations().collect::<Vec<_>>(), confirmed);

        let trace = trace.lock().unwrap();
        assert_eq!(
            trace.begins,
            [
                (0, 1),
                (1, 2),
                (1, 2),
                (1, 3),
                (1, 4),
                (4, 5),
                (4, 6),
                (4, 7)
            ]
        );
        assert_eq!(
            trace.rows,
            std::iter::once((1, 1, *local.uuid().as_bytes()))
                .chain(std::iter::once((1, 1, *second.uuid().as_bytes())))
                .chain((2..=5).flat_map(|id| {
                    [
                        (id, 3, *local.uuid().as_bytes()),
                        (id, 4, *local.uuid().as_bytes()),
                    ]
                }))
                .chain(std::iter::once((6, 3, *local.uuid().as_bytes())))
                .collect::<Vec<_>>()
        );
        // Policy follows the specific row, including rollback and abandoned candidates.
        assert_eq!(
            trace.policies,
            [
                [3, 0],
                [1, 1], // Starting accounts.
                [3, 0],
                [3, 2], // Retired and replacement rows for attempt 2.
                [3, 0],
                [3, 2], // The same selections for attempt 3.
                [3, 0],
                [3, 2], // The confirmed replacement at attempt 4.
                [3, 2],
                [3, 0], // The incumbent and abandoned return at attempt 5.
                [3, 2], // The refused incumbent retirement at attempt 6.
            ]
        );
        assert_eq!(
            trace.steps,
            [
                (1, 1),
                (1, 2),
                (1, 4),
                (2, 1),
                (2, 3),
                (2, 4),
                (3, 1),
                (3, 2),
                (3, 3),
                (3, 3),
                (3, 4),
                (4, 1),
                (4, 2),
                (4, 4),
                (5, 4),
                (5, 4),
                (6, 4),
                (7, 4),
            ]
        );
    }
}

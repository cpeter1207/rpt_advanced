//! Core and physical preparations share one reservation until actual aggregate adoption.
use super::{
    Audio, Device, GenerationControl, Host, Lease, StationAudio, StationPeers, TextExecutor,
    media_worker,
    native::{Plans, RadioTicket},
    prepared,
};
use crate::{
    management::native::AccountCredentials, services::StationBinding, worker::LocalRingUpdate,
};
use rpt_advanced_core::{
    config::resources::{
        candidate::{ResourceId, ResourceKind, ResourceScope},
        generation::RuntimeConfiguration,
        profiles::credentials::CredentialSlot,
    },
    runtime::{PreparedConfigurationTransition, RuntimeClock, RuntimeError},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

pub(super) struct CoreCandidate {
    core: PreparedConfigurationTransition<Audio, GenerationControl>,
    text: TextExecutor,
    bindings: BTreeMap<ResourceId, (Arc<Mutex<Lease>>, Arc<StationBinding>)>,
}

pub(super) struct Adopting {
    revision: String,
    plans: Plans,
    credentials: Arc<AccountCredentials>,
    inputs: Arc<crate::management::ProfileInputs>,
}

impl Host {
    pub(crate) fn prepare_core(
        &mut self,
        ticket: &RadioTicket,
        configuration: Arc<RuntimeConfiguration>,
        clock: RuntimeClock,
    ) -> Result<(), RuntimeError> {
        if configuration.protocols.ports().any(|(_, port)| {
            port.metadata.enabled
                && port
                    .echolink
                    .as_ref()
                    .is_some_and(|account| account.settings.enabled)
        }) && self.services.echo_provider().is_err()
        {
            return Err(RuntimeError::Preparation);
        }
        if crate::directory::account_plans(&configuration)
            .next()
            .is_some()
            && self.services.asl_provider().is_err()
        {
            return Err(RuntimeError::Preparation);
        }
        self.media.validate_message_uploads(
            &configuration,
            self.runtime.modular_configuration().map(Arc::as_ref),
        )?;
        let basis = self.modular_site_basis(ticket)?;
        let services = self.services;
        let epoch = self.epoch;
        let owner = &mut self.radio_preparation;
        // modular_site_basis already validated the staged reservation.
        let (_, plans) = owner.staged.as_ref().ok_or(RuntimeError::Rejected)?;
        if owner.core.is_some() {
            return Err(RuntimeError::Rejected);
        }
        let mut text = TextExecutor::prepare(plans.0.len().max(1), self.media.clone())
            .map_err(|_| RuntimeError::Preparation)?;
        let previous_lease = |name: &str| {
            self.leases
                .iter()
                .rev()
                .find(|(local, _)| local == name)
                .map(|(_, lease)| lease)
        };
        let mut fresh_leases = BTreeMap::new();
        let core = self.runtime.prepare_configuration(
            configuration,
            &self.media,
            |port, settings| {
                let name = port.to_string();
                let plan = plans.0.get(&port).ok_or(RuntimeError::MissingNode)?;
                let mut candidate = prepared(
                    &name,
                    settings,
                    StationPeers {
                        links: &self.peers,
                        calls: Some(&self.phone_calls),
                        applications: &[],
                    },
                    media_worker(&mut self.media_workers, &name)?,
                    &mut text,
                    services,
                    StationAudio::Modular(plan),
                )?;
                let previous = previous_lease(&name)
                    .map(|lease| lease.lock().unwrap_or_else(|e| e.into_inner()));
                if let Some(worker) = previous.as_ref().and_then(|lease| lease.worker.as_ref()) {
                    let target = settings.squelch_delay_ms.max(worker.minimum_delay_ms());
                    if worker.squelch_delay_ms() != target {
                        candidate.control.local_update = Some(
                            LocalRingUpdate::prepare(target)
                                .map_err(|_| RuntimeError::Preparation)?,
                        );
                        candidate.control.awaiting_local = true;
                    }
                }
                Ok((candidate, basis.replaced.contains(&name)))
            },
            |port, _| {
                // The aggregate requests a new device after it evicts stopped incumbents.
                // Its new NodeHost must register its own callback pair on this lease.
                let lease = Arc::new(Mutex::new(Lease {
                    binding: Default::default(),
                    maintenance: None,
                    quiesced: false,
                    quiescing: false,
                    owners: None,
                    worker: None,
                    epoch,
                    status: crate::worker::RadioStatus::with_epoch(epoch),
                }));
                fresh_leases.insert(port, Arc::clone(&lease));
                Ok(Box::new(Device {
                    name: port.to_string(),
                    lease,
                    services,
                }))
            },
            clock,
        )?;
        let mut bindings = BTreeMap::new();
        for (id, plan) in &plans.0 {
            let lease = fresh_leases
                .remove(id)
                .or_else(|| previous_lease(&id.to_string()).cloned())
                .ok_or(RuntimeError::Device)?;
            let binding = services
                .prepare_station_binding(&plan.station, ticket.serial)
                .map_err(|_| RuntimeError::Preparation)?;
            bindings.insert(*id, (lease, Arc::new(binding)));
        }
        owner.core = Some(CoreCandidate {
            core,
            text,
            bindings,
        });
        Ok(())
    }

    pub(crate) fn bind_core_credentials(
        &mut self,
        ticket: &RadioTicket,
        domain: &RuntimeConfiguration,
        credentials: AccountCredentials,
    ) -> Result<Arc<AccountCredentials>, RuntimeError> {
        self.staged_plans(ticket)?;
        let transition = &mut self
            .radio_preparation
            .core
            .as_mut()
            .ok_or(RuntimeError::Rejected)?
            .core;
        for (port, _) in domain.protocols.ports().filter(|(_, p)| p.metadata.enabled) {
            let scope = ResourceScope::Port(port);
            let binding = domain
                .registry
                .binding(scope, ResourceKind::Command)
                .or_else(|| {
                    // Core requires every resolved radio port to inherit from its site.
                    domain.registry.binding(
                        ResourceScope::Site(domain.registry.site_id()),
                        ResourceKind::Command,
                    )
                });
            let phc = |slot| {
                binding
                    .and_then(|b| credentials.get(b.id, slot))
                    .map(|bytes| {
                        std::str::from_utf8(bytes.expose_bytes())
                            .map_err(|_| RuntimeError::Preparation)
                    })
                    .transpose()
            };
            transition.bind_admin(
                port,
                phc(CredentialSlot::Unlock)?,
                phc(CredentialSlot::Lock)?,
            )?;
        }
        // A fully authenticated final graph may retain the existing zeroizing allocation
        // only when the bound record versions and selected owner set are identical.
        let credentials = match self.radio_preparation.credentials.as_ref() {
            Some(active) if active.matches_selection(&credentials) => Arc::clone(active),
            _ => Arc::new(credentials),
        };
        self.radio_preparation.account_owner = Some(super::native::AccountReservation {
            key: ticket.reservation(),
            attempt: ticket.serial,
            started: false,
        });
        self.prepare_private_accounts(ticket.serial, domain, &credentials)?;
        self.asl
            .prepare(self.services, ticket.serial, domain, &credentials)?;
        self.echo.prepare(
            self.services,
            ticket.serial,
            domain,
            &credentials,
            self.radio_preparation.credentials.as_deref(),
        )?;
        Ok(credentials)
    }

    pub(crate) fn verify_private_basis(&self, ticket: &RadioTicket) -> Result<(), RuntimeError> {
        self.staged_plans(ticket)?;
        if self.runtime.revision() != ticket.base_revision
            || self.runtime.revision() != self.activated_revision
        {
            return Err(RuntimeError::Rejected);
        }
        Ok(())
    }

    pub(crate) fn begin_core_adoption(
        &mut self,
        ticket: RadioTicket,
        revision: String,
        credentials: Arc<AccountCredentials>,
        inputs: Arc<crate::management::ProfileInputs>,
        clock: RuntimeClock,
    ) -> Result<bool, RuntimeError> {
        self.staged_plans(&ticket)?;
        let CoreCandidate {
            core,
            text,
            bindings,
        } = self
            .radio_preparation
            .core
            .take()
            .ok_or(RuntimeError::Rejected)?;
        if self.runtime.revision() != ticket.base_revision {
            return Err(RuntimeError::Rejected);
        }
        for (port, (lease, plan)) in &bindings {
            lease.lock().unwrap_or_else(|e| e.into_inner()).binding.next = Some(Arc::clone(plan));
            if !self.leases.iter().any(|(_, l)| Arc::ptr_eq(l, lease)) {
                self.leases.push((port.to_string(), Arc::clone(lease)));
            }
        }
        let (_, plans) = self
            .radio_preparation
            .staged
            .take()
            .expect("retained ticket");
        self.radio_preparation.adopting = Some(Adopting {
            revision,
            plans,
            credentials,
            inputs,
        });
        self.radio_preparation.rollback = None;
        self.reload_failure = None;
        self.reload_text = Some(text);
        self.cancel_target_selections();
        if let Err(error) = self.runtime.adopt_configuration(core, clock) {
            self.reload_text = None;
            self.core_adoption_error(&error);
            self.prune_leases();
            return Err(error);
        }
        self.poll_reload(clock)
    }

    pub(super) fn core_adoption_error(&mut self, error: &RuntimeError) {
        let candidate = self.radio_preparation.adopting.take();
        // Both device rejection and a busy handoff need Core's completed rollback receipt.
        if matches!(error, RuntimeError::Device | RuntimeError::Busy)
            && self.runtime.reload_rollback_confirmed()
            && self.runtime.revision() == self.activated_revision
        {
            self.radio_preparation.rollback = candidate.map(|adopting| adopting.revision);
        }
        for (_, lease) in &self.leases {
            lease.lock().unwrap_or_else(|e| e.into_inner()).binding.next = None;
        }
    }

    pub(crate) fn modular_revision_matches(&self, revision: &str) -> bool {
        self.radio_preparation.revision.as_deref() == Some(revision)
            && self.runtime.revision() == self.activated_revision
            && !self.runtime.reload_pending()
    }

    pub(crate) fn modular_rollback_confirmed(&self, revision: &str) -> bool {
        self.radio_preparation.rollback.as_deref() == Some(revision)
            && !self.runtime.reload_pending()
    }

    pub(crate) fn observed_configuration(
        &mut self,
        revision: &str,
        inputs: &Arc<crate::management::ProfileInputs>,
    ) -> Result<crate::management::Observed, RuntimeError> {
        if !self
            .radio_preparation
            .inputs
            .as_ref()
            .is_some_and(|installed| Arc::ptr_eq(installed, inputs))
            || !self.modular_revision_matches(revision)
        {
            return Err(RuntimeError::Rejected);
        }
        let domain = self
            .runtime
            .modular_configuration()
            .cloned()
            .ok_or(RuntimeError::Rejected)?;
        let mut observed = crate::management::Observed {
            active_revision: Some(revision.to_owned()),
            ..Default::default()
        };
        for (_, port) in domain.registry.port_keys() {
            if let Some(work) = self
                .runtime
                .node(&port.to_string())
                .and_then(|node| node.command_work())
            {
                observed.owners.insert(port, work.id());
            }
        }
        self.handoff_status
            .retain(|id, receipt| observed.owners.get(id) == Some(&receipt.generation));
        Ok(observed)
    }

    pub(super) fn publish_physical_plans(&mut self) {
        if let Some(Adopting {
            revision,
            plans,
            credentials,
            inputs,
        }) = self.radio_preparation.adopting.take()
        {
            for (_, lease) in &self.leases {
                let mut lease = lease.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(plan) = lease.binding.next.take() {
                    lease.binding.active = Some(plan);
                }
            }
            self.radio_preparation.inputs = Some(inputs);
            self.radio_preparation.active = plans;
            self.radio_preparation.credentials = Some(credentials);
            self.radio_preparation.revision = Some(revision);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixture::{self, station},
        host::tests::clock,
        services::HostServices,
    };
    use rpt_advanced_core::config::{EchoLinkTransport, resources::ScopeParent};
    use serde_json::json;
    use std::time::Instant;

    #[test]
    fn refused_echo_candidate_leaves_the_incumbent_until_corrected_adoption() {
        let _serial = fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let local = station::LOCAL;
        let port: ResourceId = local.parse().unwrap();
        let configuration = |node, proxy| {
            let mut rows = vec![
                (
                    local,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (
                    local,
                    ResourceKind::Allstarlink,
                    "",
                    json!({"enabled":true,"node_number":node,"lookup_method":"file"}),
                ),
            ];
            if proxy {
                rows.extend([
                    (
                        local,
                        ResourceKind::Echolink,
                        "",
                        json!({"enabled":true,"callsign":"N0CALL-R","node_number":123456,"transport":"proxy"}),
                    ),
                    (
                        local,
                        ResourceKind::EcholinkProxy,
                        "",
                        json!({"host":"127.0.0.1","port":8100}),
                    ),
                ]);
            }
            station::prepare(&[(local, "1000", json!({"inherit_from":"site"}))], &rows)
        };
        let mut table = crate::link::session::tests::peer_table(true, true, true);
        table.asl_provider = &fixture::asl::PROVIDER;
        table.managed_echo_provider = &fixture::echo::PROVIDER;
        // SAFETY: the table and the fixture providers outlive the test-owned host.
        let services = unsafe { HostServices::open(&table) }.unwrap();
        let media = crate::media::text::tests::preparer(Default::default());
        let mut host = Host::fixture_start(
            configuration(1000, false),
            media,
            services,
            Instant::now(),
            clock(),
        )
        .unwrap();
        let incumbent = Arc::clone(host.runtime.modular_configuration().unwrap());
        let revision = host.runtime.revision();

        let rejected = configuration(1001, true);
        let profile = rejected.runtime().protocols.port(port).unwrap();
        assert_eq!(profile.metadata.inherit_from, ScopeParent::Site);
        let echo = &profile.echolink.as_ref().unwrap().settings;
        assert!(echo.enabled);
        assert_eq!(echo.transport, EchoLinkTransport::Proxy);
        assert_eq!(
            host.fixture_reload(rejected, clock()),
            Err(RuntimeError::Preparation)
        );

        let abandoned = host.radio_preparation.account_owner.as_ref().unwrap();
        assert!(!abandoned.started && abandoned.key.upgrade().is_none());
        assert!(host.asl.dormant(abandoned.attempt));
        assert!(Arc::ptr_eq(
            host.runtime.modular_configuration().unwrap(),
            &incumbent
        ));
        assert_eq!(host.runtime.revision(), revision);
        assert_eq!(host.asl_account(port).unwrap().wire.get(), 1000);

        // The normal next preparation finishes the abandoned ASL candidate.
        let corrected = configuration(1001, false);
        let next = Arc::clone(corrected.runtime());
        host.fixture_reload(corrected, clock()).unwrap();
        assert!(host.radio_preparation.account_owner.is_none());
        assert!(Arc::ptr_eq(
            host.runtime.modular_configuration().unwrap(),
            &next
        ));
        assert_eq!(host.asl_account(port).unwrap().wire.get(), 1001);
        assert!(host.fixture_stop(clock().now_ms));
    }

    #[test]
    fn unopenable_uploaded_announcement_preserves_the_selected_station_and_command_binding() {
        use std::path::Path;

        // A short mono 8 kHz PCM recording, also used by the native file-provider test.
        const WAVE: &str = "UklGRoQAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YWAAAAAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADA=";
        const HASH: &[u8] =
            b"$argon2id$v=19$m=1024,t=2,p=1$Zml4dHVyZTE$B1VnpG+RsPUNLprBqRc964o5W2vBdnP8VyhbqpcwHyE";

        let _serial = fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let local = station::LOCAL;
        let site = station::SITE;
        let configuration = |upload| {
            let mut rows = vec![
                (
                    local,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (site, ResourceKind::Command, "", json!({})),
            ];
            if upload {
                rows.push((
                    site,
                    ResourceKind::Announcement,
                    "sample",
                    json!({"name":"Station clip","file_contents":WAVE}),
                ));
            }
            station::prepare(&[(local, "1000", json!({}))], &rows)
        };
        let initial = configuration(false);
        let binding = initial
            .runtime()
            .registry
            .binding(
                ResourceScope::Site(site.parse().unwrap()),
                ResourceKind::Command,
            )
            .unwrap()
            .id;
        let version = "dddddddd-dddd-4ddd-8ddd-dddddddddddd".parse().unwrap();
        let credentials = || {
            AccountCredentials::fixture(&[
                (binding, CredentialSlot::Unlock, version, HASH),
                (binding, CredentialSlot::Lock, version, HASH),
            ])
        };
        // SAFETY: the fixture descriptor and its callbacks have process lifetime.
        let services = unsafe { HostServices::open(fixture::host_descriptor()) }.unwrap();
        let media = crate::media::NativeMediaPreparer::new(
            Path::new("/dev/null/ffmpeg"),
            Path::new("unused-piper"),
            30_000,
        )
        .unwrap();
        let incumbent = Arc::clone(initial.runtime());
        let mut host = Host::fixture_start_with_credentials(
            initial,
            media,
            services,
            Instant::now(),
            clock(),
            None,
            credentials(),
        )
        .unwrap();
        let installed = Arc::clone(host.radio_preparation.credentials.as_ref().unwrap());
        for slot in [CredentialSlot::Unlock, CredentialSlot::Lock] {
            assert_eq!(installed.version(binding, slot), Some(version));
        }
        let revision = host.radio_preparation.revision.clone().unwrap();
        let malformed = AccountCredentials::fixture(&[
            (
                binding,
                CredentialSlot::Unlock,
                version,
                b"malformed digest",
            ),
            (binding, CredentialSlot::Lock, version, HASH),
        ]);
        assert_eq!(
            host.fixture_reload_with_credentials(configuration(false), clock(), None, malformed),
            Err(RuntimeError::Preparation)
        );
        assert!(host.modular_revision_matches(&revision));
        assert!(host.radio_preparation.account_owner.is_none());

        let candidate = configuration(true);
        let site = ResourceScope::Site(site.parse().unwrap());
        assert_eq!(
            candidate.runtime().scopes[&site]
                .media
                .uploaded_sounds()
                .count(),
            1
        );
        assert_eq!(
            host.fixture_reload_with_credentials(candidate, clock(), None, credentials()),
            Err(RuntimeError::Preparation)
        );

        assert!(host.modular_revision_matches(&revision));
        assert!(Arc::ptr_eq(
            host.runtime.modular_configuration().unwrap(),
            &incumbent
        ));
        assert!(Arc::ptr_eq(
            host.radio_preparation.credentials.as_ref().unwrap(),
            &installed
        ));
        assert!(host.fixture_stop(clock().now_ms));
    }
}

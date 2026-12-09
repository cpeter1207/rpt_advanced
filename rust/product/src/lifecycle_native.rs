//! Checked modular transitions use the existing serialized station and physical owners.
use super::Engine;
use crate::{
    host::{RadioTicket, SiteBasis},
    site::{
        acquisition::{Acquisition, PreparedAcquisition},
        backends::SiteBackends,
        radio::RadioSite,
    },
};
use rpt_advanced_core::{
    config::resources::{candidate::ResourceScope, generation::RuntimeConfiguration},
    runtime::RuntimeError,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

/// Dormant candidates for the existing equipment barrier. The writer retains these
/// workers off control until the real host accepts them or they are discarded.
pub(crate) struct PreparedSite {
    revision: u64,
    replaced: BTreeSet<String>,
    acquisition: PreparedAcquisition,
    radio: RadioSite,
}

impl Engine {
    pub(crate) fn prepare_modular_sites(
        self: &Arc<Self>,
        configuration: &RuntimeConfiguration,
        ticket: &RadioTicket,
    ) -> Result<PreparedSite, RuntimeError> {
        let ticket = ticket.clone();
        let SiteBasis {
            revision,
            known,
            replaced,
        } = self.run(move |host| host.modular_site_basis(&ticket))?;
        // Each physical definition is bound only by the scoped acquisition plan.
        // Full inherited equipment views are for evaluating the invoking scope's policy.
        let settings: BTreeMap<_, _> = configuration
            .acquisition
            .iter()
            .map(|(scope, settings)| {
                let (ResourceScope::Site(id) | ResourceScope::Port(id)) = scope;
                (id.to_string(), settings.clone())
            })
            .collect();
        let providers = Arc::new(SiteBackends::load_modular(
            settings.values(),
            configuration.devices.clone(),
        )?);
        let acquisition = Acquisition::prepare_reload(&settings, providers, self.origin, known)
            .map_err(|_| RuntimeError::Preparation)?;
        let radio = RadioSite::prepare_modular(&settings).map_err(|_| RuntimeError::Preparation)?;
        Ok(PreparedSite {
            revision,
            replaced,
            acquisition,
            radio,
        })
    }

    pub(crate) fn begin_modular_sites(
        self: &Arc<Self>,
        plan: PreparedSite,
    ) -> Result<(), RuntimeError> {
        let PreparedSite {
            revision,
            replaced,
            acquisition,
            radio,
        } = plan;
        let held = Arc::new(Mutex::new((Some(acquisition), Some(radio))));
        let candidate = Arc::clone(&held);
        // Rejected late work can release its extra reference on the executor.
        // The writer still owns the original and joins unused dormant workers here.
        self.run(move |host| {
            let mut pair = candidate.lock().unwrap_or_else(|error| error.into_inner());
            let (acquisition, radio) = &mut *pair;
            host.begin_site_reload(revision, acquisition, radio, &replaced)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixture::{self, station},
        lifecycle::{
            SKIP_TICKER_THREAD,
            tests::{fixture_engine, fixture_stop},
        },
        management::{Fault, Runtime, native::NativeRuntime},
    };
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::json;
    use std::{path::Path, sync::atomic::Ordering};

    #[test]
    fn unavailable_selected_site_provider_preserves_the_running_radio() {
        let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(fixture_stop(), 0);
        SKIP_TICKER_THREAD.store(true, Ordering::Release);
        let configuration = |enabled| {
            station::prepare(
                &[(station::LOCAL, "1000", json!({}))],
                &[
                    (
                        station::LOCAL,
                        ResourceKind::Interface,
                        "",
                        json!({"audio":{"device_identifier":"usb"}}),
                    ),
                    (
                        station::SITE,
                        ResourceKind::Input,
                        "contact",
                        json!({"enabled":enabled,"source":{"type":"gpiod","device":"/dev/gpiochip0","line":"0"}}),
                    ),
                ],
            )
        };
        // SAFETY: the fixture descriptors and their callbacks have process lifetime.
        let engine = unsafe {
            fixture_engine(
                configuration(false),
                fixture::host_descriptor(),
                fixture::control_descriptor(),
            )
        }
        .unwrap();
        let runtime = NativeRuntime::new(engine);
        let before = runtime.observed();
        let opens = fixture::RADIO_OPENS.load(Ordering::Acquire);
        let candidate = configuration(true);
        assert!(candidate.runtime().acquisition.values().any(|scope| {
            scope
                .inputs
                .iter()
                .any(|input| input.name == "contact" && input.enabled)
        }));

        let missing = Path::new("/dev/null");
        SiteBackends::fixture_modular_directory(missing);
        assert!(matches!(
            runtime.prepare(&candidate, "selected-provider-unavailable"),
            Err(Fault::Unavailable)
        ));
        let after = runtime.observed();
        assert_eq!(after.active_revision, before.active_revision);
        assert_eq!(after.owners, before.owners);
        assert!(runtime.permits_save(before.active_revision.as_deref().unwrap()));

        SiteBackends::fixture_modular_directory(missing);
        assert!(
            runtime
                .prepare(&configuration(false), "provider-unselected")
                .is_ok()
        );
        assert_eq!(fixture::RADIO_OPENS.load(Ordering::Acquire), opens);
        assert_eq!(fixture_stop(), 0);
    }
}

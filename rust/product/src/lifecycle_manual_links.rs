//! Reconcile manual link intent outside the serialized radio/control job.

use super::{Engine, Host};
use crate::management::{Fault, ManagedStore, manual_links::ManualLinks};
use rpt_advanced_core::config::resources::candidate::ResourceId;
use std::{collections::BTreeSet, sync::Arc};

#[derive(Default)]
pub(super) struct Persistence {
    saved: Option<ManualLinks>,
    active: BTreeSet<ResourceId>,
    warned: bool,
}

/// Keep unavailable ports' saved intent until their actual owner is available.
fn capture(
    host: &mut Host,
    mut saved: ManualLinks,
    previously_active: &BTreeSet<ResourceId>,
    now_ms: u64,
    restore: bool,
) -> (ManualLinks, BTreeSet<ResourceId>) {
    let selected = host.runtime.modular_configuration().cloned();
    let ports = selected
        .iter()
        .flat_map(|domain| domain.registry.port_keys());
    let mut active = BTreeSet::new();
    for (_, port) in ports {
        let Some(node) = host.runtime.node(&port.to_string()) else {
            continue;
        };
        if node.status(now_ms).active.is_none() {
            continue;
        }
        active.insert(port);
        let links = node.links();
        if restore
            && !previously_active.contains(&port)
            && let Some(peers) = saved.get(&port)
        {
            for (peer, &mode) in peers {
                // Current access and ownership can reject a formerly permitted peer.
                let _ = links.restore_manual_permanent_link(peer, mode, now_ms);
            }
        }
        let peers = links.manual_permanent_links();
        if peers.is_empty() {
            saved.remove(&port);
        } else {
            saved.insert(port, peers.into_iter().collect());
        }
    }
    (saved, active)
}

impl Engine {
    fn synchronize_manual_links(
        self: &Arc<Self>,
        store: &ManagedStore,
        state: &mut Persistence,
        now_ms: u64,
        stopping: bool,
    ) -> Result<(), Fault> {
        if state.saved.is_none() {
            if stopping {
                // A startup that never loaded the record must not overwrite it.
                return Ok(());
            }
            // Cold-start adoption uses the same nonblocking store edit lock.
            // Once an active port is published, that startup acquisition is complete.
            let active = self
                .run(move |host| {
                    Ok(host.runtime.status(now_ms).iter().any(|(name, status)| {
                        status.active.is_some() && name.parse::<ResourceId>().is_ok()
                    }))
                })
                .map_err(|_| Fault::Unavailable)?;
            if !active {
                return Ok(());
            }
            state.saved = Some(store.read_manual_links()?);
        }
        let saved = state.saved.as_ref().expect("loaded manual links");
        let requested = saved.clone();
        let previous = state.active.clone();
        let snapshot =
            move |host: &mut Host| capture(host, requested, &previous, now_ms, !stopping);
        let (next, active) = if stopping {
            self.site_control(snapshot)
        } else {
            self.run(move |host| Ok(snapshot(host)))
        }
        .map_err(|_| Fault::Unavailable)?;
        state.active = active;
        if &next != saved {
            store.save_manual_links(&next)?;
            state.saved = Some(next);
        }
        Ok(())
    }

    /// Synchronize intent changes away from callbacks; a failed save retains the prior record.
    pub(super) fn sync_manual_links(self: &Arc<Self>, now_ms: u64, stopping: bool) {
        let Some(store) = self._managed_store.as_ref() else {
            return;
        };
        let mut state = self.manual_links.lock().unwrap_or_else(|e| e.into_inner());
        let result = self.synchronize_manual_links(store, &mut state, now_ms, stopping);
        let notice = result.is_err() && !state.warned;
        state.warned = result.is_err();
        drop(state);
        if notice {
            self.services
                .scheduler_notice("Manual permanent link state could not be synchronized");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixture,
        lifecycle::tests::{fixture_engine, fixture_stop},
    };
    use rpt_advanced_core::{config::resources::candidate::ResourceKind, link::Mode};
    use rptadv_peer_support::working_files::{CaptureLimits, WorkingFiles};
    use serde_json::json;
    use std::{fs, os::unix::fs::DirBuilderExt, path::Path};

    #[test]
    fn capture_restores_an_active_port_and_retains_intent_for_an_unavailable_port() {
        let _serial = fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let local = fixture::station::LOCAL;
        let port = local.parse().unwrap();
        let unavailable = "22000000-0000-4000-8000-000000000001".parse().unwrap();
        let configuration = fixture::station::prepare(
            &[(local, "1000", json!({}))],
            &[(
                local,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            )],
        );
        // SAFETY: the linked test descriptors remain live through fixture_stop.
        let engine = unsafe {
            fixture_engine(
                configuration,
                fixture::host_descriptor(),
                fixture::control_descriptor(),
            )
        }
        .unwrap();
        let saved = ManualLinks::from([
            (port, [("2000".into(), Mode::MONITOR)].into()),
            (unavailable, [("3000".into(), Mode::TRANSCEIVE)].into()),
        ]);
        let initial = saved.clone();
        let result = engine.run(move |host| {
            let none = BTreeSet::new();
            let (without_restore, active) = capture(host, initial.clone(), &none, 0, false);
            let (restored, _) = capture(host, initial, &none, 0, true);
            let (repeated, _) = capture(host, restored.clone(), &active, 1, true);
            Ok((without_restore, restored, repeated, active))
        });
        assert_eq!(fixture_stop(), 0);
        let (without_restore, restored, repeated, active) = result.unwrap();
        assert_eq!(active, BTreeSet::from([port]));
        assert_eq!(without_restore.len(), 1);
        assert_eq!(without_restore[&unavailable], saved[&unavailable]);
        assert_eq!(restored, saved);
        assert_eq!(repeated, saved);
    }

    #[test]
    fn inactive_boot_does_not_contend_for_the_edit_guard() {
        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let path = std::env::temp_dir().join(format!("rptadv-link-startup-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        struct Cleanup<'a>(&'a Path);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(self.0);
            }
        }
        let _cleanup = Cleanup(&path);
        let id: ResourceId = "22222222-2222-4222-8222-222222222222".parse().unwrap();
        drop(WorkingFiles::provision(&path, id.uuid()).unwrap());
        let store = Arc::new(
            ManagedStore::open(
                &path,
                id,
                CaptureLimits {
                    max_paths: 16,
                    max_path_bytes: 1024,
                    max_file_bytes: 4096,
                    max_total_bytes: 8192,
                },
            )
            .unwrap(),
        );
        let files = WorkingFiles::open(&path).unwrap();
        let guard = files.try_edit().unwrap();
        // SAFETY: All descriptors and callbacks are linked for the process lifetime.
        let engine = unsafe {
            Engine::start_management(
                store,
                crate::fixture::host_descriptor(),
                crate::fixture::control_descriptor(),
                rptadv_file_adapter::rptadv_file_adapter_descriptor().cast(),
                rptadv_speech_adapter::rptadv_speech_adapter_descriptor().cast(),
                None,
            )
        }
        .unwrap();
        let local = fixture::station::LOCAL;
        let saved = ManualLinks::from([(
            local.parse().unwrap(),
            [("2000".into(), Mode::MONITOR)].into(),
        )]);
        let verify_unavailable = |engine: &Arc<Engine>, now| {
            let expected = saved.clone();
            let (captured, active) = engine
                .run(move |host| Ok(capture(host, expected, &BTreeSet::new(), now, true)))
                .unwrap();
            assert_eq!(captured, saved);
            assert!(active.is_empty());
        };
        verify_unavailable(&engine, 0);
        engine.sync_manual_links(0, false);
        let deferred = {
            let state = engine.manual_links.lock().unwrap();
            state.saved.is_none() && !state.warned
        };
        // A removed port with outstanding work still has a status row while it drains.
        let clock = engine.clock();
        let held = engine
            .run(move |host| {
                let live = fixture::station::prepare(
                    &[(local, "1000", json!({}))],
                    &[(
                        local,
                        ResourceKind::Interface,
                        "",
                        json!({"audio":{"device_identifier":"usb"}}),
                    )],
                );
                host.fixture_reload(live, clock)?;
                let held = host.runtime.node(local).unwrap().work().unwrap();
                host.fixture_reload(fixture::station::prepare(&[], &[]), clock)?;
                let rows = host.runtime.status(clock.now_ms);
                let [(name, status)] = rows.as_slice() else {
                    panic!("the retiring port must remain visible");
                };
                assert_eq!(name, local);
                assert_eq!(status.active, None);
                assert_eq!(status.retiring, Some(held.id()));
                Ok(held)
            })
            .unwrap();
        verify_unavailable(&engine, clock.now_ms);
        engine.sync_manual_links(clock.now_ms, false);
        let retiring_deferred = {
            let state = engine.manual_links.lock().unwrap();
            state.saved.is_none() && !state.warned
        };
        drop(held);
        drop(guard);
        assert!(engine.stop());
        assert!(
            retiring_deferred,
            "a retiring port must not start link restoration"
        );
        assert!(
            deferred,
            "management-only startup must defer the guarded read"
        );
    }
}

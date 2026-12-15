//! Explicit recovery prepares the accepted or imported public generation before touching state.
use super::*;
use crate::configuration_transaction::import::import_working;
use rpt_advanced_core::config::resources::manifest::{ContentHash, PublicManifest};
use rptadv_peer_support::working_files::WorkingSnapshot;

pub(super) struct Recovery<P> {
    expected: ContentHash,
    target: String,
    work: Option<Save>,
    prepared: P,
}
struct Save {
    source: WorkingSnapshot,
    admission: Admission,
    manifest: PublicManifest,
    objects: Vec<(Id, Vec<u8>)>,
    compiled: Box<PreparedConfiguration>,
}

impl<R: Runtime> Backend<R> {
    pub(super) fn desired_validator(&self, snapshot: &Snapshot) -> Result<String, Fault> {
        let relative = "/status/desired/";
        let full = format!("{}{relative}", self.api.mount);
        let (route, params) = self.api.lookup(&full)?;
        let doc = self.api.read(
            route,
            params,
            relative,
            Some(snapshot),
            &self.runtime.observed(),
            None,
        )?;
        Ok(validator(&full, &snapshot.revision, &doc))
    }

    fn prepare_recovered_radio(
        &self,
        configuration: &PreparedConfiguration,
        revision: &str,
    ) -> Result<R::Prepared, Fault> {
        self.runtime.recover_radio_previews()?;
        self.clear_radio_previews(false)?;
        self.runtime.prepare(configuration, revision)
    }

    pub(super) fn prepare_recovery(
        &self,
        tx: &Transaction<'_, '_>,
        selected: &Selected,
        body: &Value,
    ) -> Result<Recovery<R::Prepared>, Fault> {
        let snapshot = self.snapshot(selected, None)?;
        if body["desired_etag"].as_str() != Some(&self.desired_validator(&snapshot)?) {
            return Err(Fault::PreconditionFailed);
        }
        if selected.bookkeeping_fault && body["action"]["action"] != "apply_configuration" {
            return Err(Fault::Storage);
        }
        let name = body["action"]["action"].as_str().ok_or(Fault::Invalid)?;
        if name == "apply_configuration" {
            let configuration = snapshot.views.result.as_ref().map_err(|e| *e)?;
            for warning in &configuration.public.warnings {
                self.runtime.diagnostic(*warning);
            }
            if selected.status == StartupStatus::ExternalEdit || selected.state.journal.is_some() {
                return Err(Fault::Conflict);
            }
            let prepared = self.prepare_recovered_radio(configuration, &snapshot.revision)?;
            return Ok(Recovery {
                expected: selected.digest,
                target: snapshot.revision,
                work: None,
                prepared,
            });
        }
        let source = tx.inventory()?;
        let working = ContentHash::from_bytes(*source.fingerprint().as_bytes());
        if body["working_fingerprint"]
            .as_str()
            .and_then(|s| s.parse::<ContentHash>().ok())
            != Some(working)
        {
            return Err(Fault::PreconditionFailed);
        }
        let target = fresh()?;
        let zone = crate::schedule_zone::capture();
        let draft = import_working(&source, selected.desired.manifest().registry())?;
        let mut graph = Graph::import(&draft, &selected.desired)?;
        graph.preserve_legacy_multiport(&selected.desired)?;
        let initial = graph.manifest(target)?;
        let candidate = graph.assemble(&initial)?;
        validate_port_transition(selected, &candidate)?;
        let validated = PreparedConfiguration::prepare(&candidate, zone.as_deref(), &self.inputs)?;
        for warning in &validated.public.warnings {
            self.runtime.diagnostic(*warning);
        }
        for binding in initial
            .registry()
            .bindings()
            .filter(|b| draft.envelope(b.id).is_some())
        {
            graph.replace(binding, validated.public.normalized(binding)?)?;
        }
        let manifest = graph.manifest(target)?;
        let candidate = graph.assemble(&manifest)?;
        let compiled = PreparedConfiguration::prepare(&candidate, zone.as_deref(), &self.inputs)?;
        let prepared = self.prepare_recovered_radio(&compiled, manifest.revision().as_str())?;
        let objects = graph
            .changed()
            .into_iter()
            .map(|(id, bytes)| (id, bytes.to_vec()))
            .collect();
        Ok(Recovery {
            expected: selected.digest,
            target: target.to_string(),
            work: Some(Save {
                source,
                admission: Admission::Reload {
                    state: selected.digest,
                    working,
                },
                manifest,
                objects,
                compiled: Box::new(compiled),
            }),
            prepared,
        })
    }

    pub(super) fn execute_recovery(&self, mut r: Recovery<R::Prepared>) -> Result<(), Fault> {
        #[cfg(test)]
        self.runtime.before_recovery_recheck();
        {
            let guard = self.store.files.try_edit().map_err(lock_error)?;
            self.admit_writer(&guard, None)?;
            let tx = Transaction::new(&guard, self.store.limits).with_write_key(&self.key);
            #[cfg(test)]
            let checkpoint = |point| {
                if point == crate::configuration_transaction::Boundary::DesiredSync
                    && !self.runtime.recovery_desired_rename_observed()
                {
                    Err(TransactionError::DurabilityUnknown)
                } else {
                    Ok(())
                }
            };
            #[cfg(test)]
            let tx = tx.with_checkpoint(&checkpoint);
            let selected = tx.inspect()?;
            if selected.digest != r.expected {
                return Err(Fault::PreconditionFailed);
            }
            if let Some(save) = r.work {
                let refs = save
                    .objects
                    .iter()
                    .map(|(id, v)| (*id, v.as_slice()))
                    .collect::<Vec<_>>();
                let (receipt, _) = tx
                    .commit_prepared(
                        Publication {
                            admission: save.admission,
                            source: &save.source,
                            manifest: &save.manifest,
                            objects: &refs,
                            journal_id: fresh()?,
                            edits: &[],
                        },
                        |credentials| {
                            self.runtime
                                .prepare_credentials(&mut r.prepared, credentials)
                                .map_err(|_| TransactionError::Conflict)
                        },
                    )
                    .map_err(|error| {
                        if error == TransactionError::DurabilityUnknown {
                            self.runtime
                                .inhibit_uncertain(Some(&r.target), Fault::DurabilityUnknown);
                        }
                        Fault::from(error)
                    })?;
                self.complete_publication(&tx, &receipt.desired, *save.compiled)?;
            } else {
                if selected.status == StartupStatus::ExternalEdit {
                    return Err(Fault::Conflict);
                }
                self.runtime.prepare_credentials(
                    &mut r.prepared,
                    selected
                        .private
                        .credentials()
                        .map_err(|_| Fault::Unavailable)?,
                )?;
                // Only an explicit apply can repair an already-recorded bookkeeping fault.
                // Final private, working-tree and storage verification still applies.
                self.admit_selected(
                    &tx,
                    &selected.state.desired,
                    selected.bookkeeping_fault,
                    None,
                    None,
                )?;
            }
        }
        #[cfg(test)]
        self.runtime.after_publication();
        let outcome = self.adopt(&r.target, r.prepared);
        self.finish_adoption(&r.target, outcome)
            .map_err(|_| Fault::DurabilityUnknown)?;
        match outcome {
            Activation::Confirmed => Ok(()),
            Activation::Failed => Err(Fault::Conflict),
            _ => Err(Fault::DurabilityUnknown),
        }
    }
}

//! Optional synchronous dynamic boundary; the executable carries no store algorithms.
use super::*;
use crate::{abi, management::factory_defaults};
use rpt_advanced_core::config::resources::candidate::{
    ResourceBinding, ResourceKind, ResourceScope,
};
use rptadv_peer_support::working_files::WorkingFiles;
use serde_json::{Value, json};
use std::{
    ffi::{c_char, c_void},
    path::Path,
};

const LIMITS: CaptureLimits = CaptureLimits {
    max_paths: 8192,
    max_path_bytes: 512,
    max_file_bytes: 8 * 1024 * 1024,
    max_total_bytes: 64 * 1024 * 1024,
};
static DESCRIPTOR: abi::rptadv_store_maintenance_v1 = abi::rptadv_store_maintenance_v1 {
    struct_size: std::mem::size_of::<abi::rptadv_store_maintenance_v1>() as u32,
    abi_version: 1,
    capability: *b"rptadv.store1\0\0\0",
    run: Some(run),
};
/// Return the independent optional local protected-store maintenance boundary.
#[unsafe(no_mangle)]
pub extern "C" fn rptadv_product_store_maintenance_descriptor_v1()
-> *const abi::rptadv_store_maintenance_v1 {
    &DESCRIPTOR
}
fn error_name(error: MaintenanceError) -> &'static str {
    match error {
        MaintenanceError::InvalidGraph => "invalid_graph",
        MaintenanceError::WrongStore => "wrong_store",
        MaintenanceError::Conflict => "conflict",
        MaintenanceError::SecretsUnavailable => "secrets_unavailable",
        MaintenanceError::ExternalEdit => "external_edit",
        MaintenanceError::DurabilityUnknown => "durability_unknown",
        MaintenanceError::Limits => "limits",
    }
}
unsafe extern "C" fn run(
    operation: u32,
    request: *const c_char,
    length: usize,
    sink: abi::rptadv_text_sink_v1,
    context: *mut c_void,
) -> i32 {
    let result = std::panic::catch_unwind(|| {
        if request.is_null() || length == 0 || length > 64 * 1024 {
            return Err(MaintenanceError::Limits);
        }
        // The ABI requires the caller's readable span to remain alive for this call.
        let bytes = unsafe { std::slice::from_raw_parts(request.cast::<u8>(), length) };
        let value = rptadv_json::decode_value(bytes).map_err(|_| MaintenanceError::InvalidGraph)?;
        execute(
            operation,
            &value,
            #[cfg(test)]
            None,
        )
    })
    .unwrap_or(Err(MaintenanceError::InvalidGraph));
    let (status, value) = match result {
        Ok(value) => (0, value),
        Err(error) => (-1, json!({"status":"failed","error":error_name(error)})),
    };
    if let Some(sink) = sink {
        let response = value.to_string();
        // The sink obeys the same borrowed synchronous/no-unwind contract.
        unsafe { sink(context, response.as_ptr().cast::<c_char>(), response.len()) };
    }
    status
}
fn text<'a>(value: &'a Value, name: &str) -> Result<&'a str, MaintenanceError> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or(MaintenanceError::InvalidGraph)
}
fn expected(value: &Value) -> Result<Option<ContentHash>, MaintenanceError> {
    let field = value
        .get("expected_state_sha256")
        .ok_or(MaintenanceError::Conflict)?;
    if field.is_null() {
        Ok(None)
    } else {
        field
            .as_str()
            .and_then(|s| s.parse().ok())
            .map(Some)
            .ok_or(MaintenanceError::InvalidGraph)
    }
}
pub(super) fn summary(backup: &Backup) -> Value {
    let state = backup.state();
    json!({
        "status":"complete",
        "state_sha256":record::hex(backup.digest()),
        "artifacts":backup.artifacts().count(),
        "required_key_ids":backup.required_keys().iter().map(KeyId::as_str).collect::<Vec<_>>(),
        "desired_revision":state.desired.revision.as_str(),
        "last_known_good_revision":state.last_known_good.as_ref().map(|r| r.revision.as_str()),
    })
}
fn snapshot(path: &Path, store: ResourceId) -> Result<Backup, MaintenanceError> {
    let owner = WorkingFiles::open(path).map_err(|_| MaintenanceError::InvalidGraph)?;
    let guard = owner.try_edit().map_err(|_| MaintenanceError::Conflict)?;
    Maintenance::new(&guard, store, LIMITS).capture()
}
/// Probe under the writer lease before initializing an unselected destination.
fn destination(
    path: &Path,
    store: ResourceId,
    preflight: impl FnOnce(Option<EditGuard<'_>>) -> Result<(), MaintenanceError>,
) -> Result<(WorkingFiles, Option<WriterLease>), MaintenanceError> {
    let owner = WorkingFiles::open(path).map_err(|_| MaintenanceError::InvalidGraph)?;
    let lease = owner
        .try_writer_lease()
        .map_err(|_| MaintenanceError::Conflict)?;
    let guard = match owner.try_edit() {
        Ok(guard) => Some(guard),
        Err(CaptureError::Missing) => None,
        Err(_) => return Err(MaintenanceError::Conflict),
    };
    let established = match &guard {
        Some(guard) => guard
            .read_state(LIMITS.max_file_bytes)
            .map_err(|_| MaintenanceError::InvalidGraph)?
            .is_some(),
        None => false,
    };
    preflight(guard)?;
    if established {
        Ok((owner, Some(lease)))
    } else {
        drop(lease);
        drop(owner);
        Ok((
            WorkingFiles::provision(path, store.uuid()).map_err(|_| MaintenanceError::Conflict)?,
            None,
        ))
    }
}
struct Seed {
    manifest: PublicManifest,
    objects: Vec<(ResourceId, Vec<u8>)>,
}

/// Build the exact public startup graph. A retry supplies the IDs of its selected graph.
fn seed_manifest(
    site: ResourceId,
    revision: &str,
    sections: impl IntoIterator<Item = (ResourceBinding, Value)>,
) -> Result<Seed, MaintenanceError> {
    use rpt_advanced_core::config::resources::manifest::{ObjectReference, ObjectVersion};

    let site_binding = ResourceBinding {
        id: site,
        scope: ResourceScope::Site(site),
        kind: ResourceKind::Metadata,
    };
    let site_fields = json!({"name":"Repeater","inherit_from":null});
    let version: ObjectVersion = revision
        .parse()
        .map_err(|_| MaintenanceError::InvalidGraph)?;
    let mut objects = Vec::new();
    let mut bindings = Vec::new();
    for (binding, fields) in std::iter::once((site_binding, site_fields)).chain(sections) {
        let envelope = json!({
            "id":binding.id.to_string(), "kind":binding.kind.as_str(),
            "configuration":fields,
        })
        .to_string()
        .into_bytes();
        bindings.push((
            binding,
            Some(ObjectReference::new(version.clone(), hash(&envelope))),
        ));
        objects.push((binding.id, envelope));
    }
    let manifest = PublicManifest::new(
        revision
            .parse()
            .map_err(|_| MaintenanceError::InvalidGraph)?,
        revision
            .parse()
            .map_err(|_| MaintenanceError::InvalidGraph)?,
        site,
        &[],
        bindings,
    )
    .map_err(|_| MaintenanceError::InvalidGraph)?;
    Ok(Seed { manifest, objects })
}

/// Recognize an interrupted first publication before replaying its working changes.
fn initial_publication(selected: &Selected) -> Result<&ManifestRef, MaintenanceError> {
    let state = &selected.state;
    let journal = selected
        .journal
        .as_ref()
        .ok_or(MaintenanceError::Conflict)?;
    if journal.prior.is_some()
        || journal.source_working != fingerprint(&BTreeMap::new())
        || !journal.prune_directories.is_empty()
        || journal.changes.iter().any(|change| change.source.is_some())
        || !state.retained_recovery.is_empty()
    {
        return Err(MaintenanceError::Conflict);
    }
    let graph = &selected.desired;
    let revision: ResourceId = state
        .desired
        .revision
        .as_str()
        .parse()
        .map_err(|_| MaintenanceError::Conflict)?;
    let registry = graph.manifest().registry();
    let site = registry.site_id();
    let scope = ResourceScope::Site(site);
    // Defaults may have been upgraded since the selector was committed.
    // Reconstruct only from this manifest's already verified immutable bytes.
    let sections = graph
        .verified_objects()
        .filter(|(id, _)| *id != site)
        .map(|(id, bytes)| {
            let binding = registry
                .by_id(id)
                .filter(|b| b.scope == scope && factory_defaults::SITE_SECTIONS.contains(&b.kind))
                .ok_or(MaintenanceError::Conflict)?;
            let mut envelope =
                rptadv_json::decode_value(bytes).map_err(|_| MaintenanceError::Conflict)?;
            let fields = std::mem::take(&mut envelope["configuration"]);
            Ok((binding, fields))
        })
        .collect::<Result<Vec<_>, MaintenanceError>>()?;
    let seed = seed_manifest(site, &revision.to_string(), sections)?;
    if seed.manifest.encode().as_slice() != graph.manifest_bytes()
        || seed.objects.len() != journal.changes.len()
    {
        return Err(MaintenanceError::Conflict);
    }
    Ok(&state.desired)
}

fn initialize(
    root: &Path,
    store: ResourceId,
    key: &KeyId,
    #[cfg(test)] checkpoint: Option<&dyn Fn(Boundary) -> Result<(), TransactionError>>,
) -> Result<Value, MaintenanceError> {
    // A missing delivered key must leave even the directory layout untouched.
    load_systemd_key(key).map_err(|_| MaintenanceError::SecretsUnavailable)?;
    let (owner, lease) = destination(root, store, |_| Ok(()))?;
    let owner = owner.with_identity(store.uuid());
    let proof = lease
        .as_ref()
        .or_else(|| owner.provisioning_writer_lease())
        .ok_or(MaintenanceError::Conflict)?;
    let guard = owner.try_edit().map_err(|_| MaintenanceError::Conflict)?;
    guard
        .check_writer_lease(proof)
        .map_err(|_| MaintenanceError::Conflict)?;
    let tx = Transaction::new(&guard, LIMITS).with_write_key(key);
    #[cfg(test)]
    let tx = if let Some(checkpoint) = checkpoint {
        tx.with_checkpoint(checkpoint)
    } else {
        tx
    };
    let desired = if guard
        .read_state(LIMITS.max_file_bytes)
        .map_err(|_| MaintenanceError::InvalidGraph)?
        .is_some()
    {
        initial_publication(&tx.inspect()?)?.clone()
    } else {
        let id = || -> Result<ResourceId, MaintenanceError> {
            new_identity()
                .map_err(|_| MaintenanceError::InvalidGraph)?
                .to_string()
                .parse()
                .map_err(|_| MaintenanceError::InvalidGraph)
        };
        let site = id()?;
        let scope = ResourceScope::Site(site);
        let catalog = factory_defaults::Catalog::load().ok_or(MaintenanceError::InvalidGraph)?;
        let sections = catalog
            .site_sections()
            .map(|(kind, fields)| {
                Ok((
                    ResourceBinding {
                        id: id()?,
                        scope,
                        kind,
                    },
                    fields.clone(),
                ))
            })
            .collect::<Result<Vec<_>, MaintenanceError>>()?;
        let seed = seed_manifest(site, &id()?.to_string(), sections)?;
        let objects = seed
            .objects
            .iter()
            .map(|(id, bytes)| (*id, bytes.as_slice()))
            .collect::<Vec<_>>();
        tx.commit(
            Admission::Provision { store },
            &tx.inventory()?,
            &seed.manifest,
            &objects,
            id()?,
        )?
        .desired
    };
    tx.reconcile()?;
    let selected = tx.inspect()?;
    if selected.state.desired != desired
        || selected.state.journal.is_some()
        || selected.state.activation != Activation::Pending
        || selected.status != StartupStatus::Interrupted
    {
        return Err(MaintenanceError::Conflict);
    }
    Ok(json!({"status":"complete","revision":desired.revision.as_str(),"activation":"pending"}))
}

pub(crate) fn execute(
    operation: u32,
    value: &Value,
    #[cfg(test)] checkpoint: Option<&dyn Fn(Boundary) -> Result<(), TransactionError>>,
) -> Result<Value, MaintenanceError> {
    let fields = value.as_object().ok_or(MaintenanceError::InvalidGraph)?;
    if fields.keys().any(|key| {
        !matches!(
            key.as_str(),
            "store_root"
                | "store_uuid"
                | "other_root"
                | "expected_state_sha256"
                | "working_sha256"
                | "write_key_id"
                | "new_key_id"
                | "retained_recovery"
        )
    }) {
        return Err(MaintenanceError::InvalidGraph);
    }
    let root = Path::new(text(value, "store_root")?);
    let store: ResourceId = text(value, "store_uuid")?
        .parse()
        .map_err(|_| MaintenanceError::InvalidGraph)?;
    match operation {
        7 => {
            let key = KeyId::new(text(value, "write_key_id")?)
                .map_err(|_| MaintenanceError::InvalidGraph)?;
            initialize(
                root,
                store,
                &key,
                #[cfg(test)]
                checkpoint,
            )
        }
        1 => {
            let owner = WorkingFiles::open(root).map_err(|_| MaintenanceError::InvalidGraph)?;
            let guard = owner.try_edit().map_err(|_| MaintenanceError::Conflict)?;
            let tx = Transaction::new(&guard, LIMITS);
            let m = Maintenance::new(&guard, store, LIMITS);
            let reservation = match m.reservation() {
                Ok(Some((r, _))) => {
                    json!({"status":if r.pending.is_some() {"pending"} else {"completed"},
                    "request_sha256":record::hex(hash(&record::encode(&r.request,record::limit(LIMITS))?))})
                }
                Ok(None) => json!({"status":"none"}),
                Err(_) => json!({"status":"invalid"}),
            };
            let mut result = if guard
                .read_state(LIMITS.max_file_bytes)
                .map_err(|_| MaintenanceError::InvalidGraph)?
                .is_some()
            {
                match m.capture() {
                    Ok(backup) => summary(&backup),
                    Err(_) if reservation["status"] != "none" => json!({"status":"unavailable"}),
                    Err(error) => return Err(error),
                }
            } else if guard
                .has_bootstrap_marker(store.uuid())
                .map_err(|_| MaintenanceError::InvalidGraph)?
            {
                json!({"status":"unselected"})
            } else {
                return Err(MaintenanceError::InvalidGraph);
            };
            result["maintenance"] = reservation;
            match tx.inventory() {
                Ok(working) => result["working_sha256"] = json!(record::hex(digest(&working))),
                Err(error) if result["maintenance"]["status"] == "none" => {
                    return Err(MaintenanceError::from(error));
                }
                Err(_) => (),
            }
            Ok(result)
        }
        3 => {
            let backup = snapshot(root, store)?;
            let (owner, lease) =
                destination(Path::new(text(value, "other_root")?), store, |_| Ok(()))?;
            let proof = lease
                .as_ref()
                .or_else(|| owner.provisioning_writer_lease())
                .ok_or(MaintenanceError::Conflict)?;
            let guard = owner.try_edit().map_err(|_| MaintenanceError::Conflict)?;
            backup.write_to(&guard, proof)?;
            Ok(summary(&backup))
        }
        4 => {
            let locator = text(value, "other_root")?.to_owned();
            let key = KeyId::new(text(value, "write_key_id")?)
                .map_err(|_| MaintenanceError::InvalidGraph)?;
            let expected = expected(value)?;
            let working = match text(value, "working_sha256")? {
                "empty" => fingerprint(&BTreeMap::new()),
                text => text.parse().map_err(|_| MaintenanceError::InvalidGraph)?,
            };
            let request = Request::Restore {
                before: expected.map(record::hex),
                observed: record::hex(working),
                key: key.as_str().to_owned(),
                source: Some(locator.clone()),
            };
            let mut source = None;
            let (owner, lease) = destination(root, store, |guard| {
                let needs_source = match guard {
                    Some(guard) => {
                        Maintenance::new(&guard, store, LIMITS).restore_needs_source(&request)?
                    }
                    None => true,
                };
                if needs_source {
                    source = Some(snapshot(Path::new(&locator), store)?);
                }
                Ok(())
            })?;
            let proof = lease
                .as_ref()
                .or_else(|| owner.provisioning_writer_lease())
                .ok_or(MaintenanceError::Conflict)?;
            let guard = owner.try_edit().map_err(|_| MaintenanceError::Conflict)?;
            let maintenance = Maintenance::new(&guard, store, LIMITS);
            #[cfg(test)]
            let maintenance = if let Some(checkpoint) = checkpoint {
                maintenance.with_checkpoint(checkpoint)
            } else {
                maintenance
            };
            if let Some(answer) = maintenance.resume(proof, &request, &mut source)? {
                return Ok(answer);
            }
            let plan = maintenance.restore_with(
                proof,
                source.ok_or(MaintenanceError::Conflict)?,
                expected,
                working,
                &key,
                Some(locator),
                None,
            )?;
            let restored = maintenance.restore(proof, &plan)?;
            Ok(
                json!({"status":"complete","revision":restored.desired.revision.as_str(),"activation":"pending"}),
            )
        }
        8 => {
            let key = KeyId::new(text(value, "write_key_id")?)
                .map_err(|_| MaintenanceError::InvalidGraph)?;
            let owner = WorkingFiles::open(root).map_err(|_| MaintenanceError::InvalidGraph)?;
            let guard = owner.try_edit().map_err(|_| MaintenanceError::Conflict)?;
            let backup = Maintenance::new(&guard, store, LIMITS).verify_restore_source(&key)?;
            Ok(summary(&backup))
        }
        2 | 5 | 6 => {
            enum Operation {
                Gc,
                Rotate { old_key: KeyId, new_key: KeyId },
                Retain { key: KeyId, refs: Vec<ManifestRef> },
            }

            let owner = WorkingFiles::open(root).map_err(|_| MaintenanceError::InvalidGraph)?;
            let lease = owner
                .try_writer_lease()
                .map_err(|_| MaintenanceError::Conflict)?;
            let guard = owner.try_edit().map_err(|_| MaintenanceError::Conflict)?;
            let maintenance = Maintenance::new(&guard, store, LIMITS);
            #[cfg(test)]
            let maintenance = if let Some(checkpoint) = checkpoint {
                maintenance.with_checkpoint(checkpoint)
            } else {
                maintenance
            };
            let before = expected(value)?.ok_or(MaintenanceError::Conflict)?;
            let key =
                |name| KeyId::new(text(value, name)?).map_err(|_| MaintenanceError::InvalidGraph);
            let operation = match operation {
                2 => Operation::Gc,
                5 => Operation::Rotate {
                    old_key: key("write_key_id")?,
                    new_key: key("new_key_id")?,
                },
                _ => {
                    let rows = value
                        .get("retained_recovery")
                        .and_then(Value::as_array)
                        .ok_or(MaintenanceError::InvalidGraph)?;
                    if rows.len() > MAX_RETAINED_RECOVERY {
                        return Err(MaintenanceError::Limits);
                    }
                    let refs = rows
                        .iter()
                        .map(|row| {
                            let pin: Pin = serde_json::from_value(row.clone())
                                .map_err(|_| MaintenanceError::InvalidGraph)?;
                            pin.reference()
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    Operation::Retain {
                        key: key("write_key_id")?,
                        refs,
                    }
                }
            };
            let request = match &operation {
                Operation::Gc => Request::Gc {
                    before: record::hex(before),
                },
                Operation::Rotate { old_key, new_key } => Request::Rotate {
                    before: record::hex(before),
                    old_key: old_key.as_str().into(),
                    new_key: new_key.as_str().into(),
                },
                Operation::Retain { key, refs } => Maintenance::pin_request(before, refs, key),
            };
            if let Some(answer) = maintenance.resume(&lease, &request, &mut None)? {
                return Ok(answer);
            }
            if maintenance.capture()?.digest() != before {
                return Err(MaintenanceError::Conflict);
            }
            match operation {
                Operation::Gc => {
                    let plan = maintenance.plan_gc(&lease)?;
                    let removed = plan.paths().count();
                    maintenance.collect(&lease, &plan)?;
                    Ok(json!({"status":"complete","removed":removed}))
                }
                Operation::Rotate { old_key, new_key } => {
                    let plan = maintenance.prepare_rotation(&lease, &old_key, &new_key)?;
                    maintenance.rotate(&lease, &plan)?;
                    Ok(summary(&maintenance.capture()?))
                }
                Operation::Retain { key, refs } => {
                    maintenance.retain_inner(&lease, before, &refs, &key)?;
                    Ok(summary(&maintenance.capture()?))
                }
            }
        }
        _ => Err(MaintenanceError::InvalidGraph),
    }
}

#[cfg(test)]
mod factory_seed_tests {
    use super::*;
    use rpt_advanced_core::config::resources::candidate::{CapturedResource, ModularCandidate};

    #[test]
    fn maintenance_descriptor_reports_size_and_request_errors() {
        unsafe extern "C" fn collect(context: *mut c_void, text: *const c_char, len: usize) {
            // SAFETY: run calls this sink synchronously with readable response bytes.
            let response = unsafe { &mut *context.cast::<Vec<u8>>() };
            response.extend_from_slice(unsafe { std::slice::from_raw_parts(text.cast(), len) });
        }

        let oversized = vec![b' '; 64 * 1024 + 1];
        let unknown_operation =
            br#"{"store_root":"/unused","store_uuid":"00000000-0000-4000-8000-000000000001"}"#;
        let missing = new_identity().unwrap().to_string();
        let unprovisioned = std::env::temp_dir().join(format!("rptadv-store-{missing}"));
        let no_key = serde_json::to_vec(&json!({
            "store_root": unprovisioned,
            "store_uuid": missing,
            "write_key_id": missing,
        }))
        .unwrap();
        let restore_without_precondition = serde_json::to_vec(&json!({
            "store_root": unprovisioned,
            "store_uuid": missing,
            "other_root": "/unused",
            "write_key_id": missing,
            "working_sha256": "empty",
        }))
        .unwrap();
        let run = DESCRIPTOR.run.unwrap();
        for (operation, request, error) in [
            (0, &b""[..], "limits"),
            (0, oversized.as_slice(), "limits"),
            (0, &br#"{"store_rooot":"/unused"}"#[..], "invalid_graph"),
            (0, unknown_operation.as_slice(), "invalid_graph"),
            (4, restore_without_precondition.as_slice(), "conflict"),
            (7, no_key.as_slice(), "secrets_unavailable"),
        ] {
            let mut response = Vec::<u8>::new();
            // SAFETY: the request and response buffer outlive the synchronous ABI call.
            let status = unsafe {
                run(
                    operation,
                    request.as_ptr().cast(),
                    request.len(),
                    Some(collect),
                    std::ptr::from_mut(&mut response).cast(),
                )
            };
            assert_eq!(status, -1);
            assert_eq!(
                rptadv_json::decode_value(&response).unwrap(),
                json!({"status":"failed","error":error})
            );
        }
        assert!(!unprovisioned.exists());
        assert_eq!(
            MaintenanceError::from(TransactionError::SecretsUnavailable),
            MaintenanceError::SecretsUnavailable
        );
        // SAFETY: Same readable request span, with no response callback.
        assert_eq!(
            unsafe {
                run(
                    0,
                    unknown_operation.as_ptr().cast(),
                    unknown_operation.len(),
                    None,
                    std::ptr::null_mut(),
                )
            },
            -1
        );
    }

    #[test]
    fn uncertain_public_activation_has_a_distinct_maintenance_abi_status() {
        use crate::configuration_transaction::tests::with_public_transaction;

        with_public_transaction(|guard, store, limits| {
            let tx = Transaction::new(guard, limits);
            let selected = tx.inspect().unwrap();
            let checkpoint = |point| {
                if point == Boundary::FinalSync {
                    Err(TransactionError::DurabilityUnknown)
                } else {
                    Ok(())
                }
            };
            let failed = Transaction::new(guard, limits)
                .with_checkpoint(&checkpoint)
                .record_activation(&selected, Activation::RecoveryRequired)
                .unwrap_err();
            assert_eq!(failed.error, TransactionError::DurabilityUnknown);
            assert_eq!(error_name(failed.error.into()), "durability_unknown");

            let visible = tx.inspect().unwrap();
            assert_eq!(visible.state.activation, Activation::RecoveryRequired);
            assert!(visible.bookkeeping_fault);
            tx.record_activation(&visible, Activation::RecoveryRequired)
                .unwrap();
            let recovered = Maintenance::new(guard, store, limits).capture().unwrap();
            assert_eq!(recovered.digest(), visible.digest);
            assert!(!tx.inspect().unwrap().bookkeeping_fault);
        });
    }

    #[test]
    fn interrupted_seed_replays_selected_bytes_after_catalog_changes() {
        check_interrupted_first_publication(false);
    }

    #[test]
    fn interrupted_first_publication_rejects_an_operator_port_graph() {
        check_interrupted_first_publication(true);
    }

    fn check_interrupted_first_publication(with_port: bool) {
        use rpt_advanced_core::config::resources::{PortKey, manifest::ObjectReference};
        use std::{fs, os::unix::fs::DirBuilderExt};

        let next_id = || {
            new_identity()
                .unwrap()
                .to_string()
                .parse::<ResourceId>()
                .unwrap()
        };
        let store = next_id();
        let site = next_id();
        let scope = ResourceScope::Site(site);
        let root = std::env::temp_dir().join(format!("rptadv-defaults-seed-{store}"));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let owner = WorkingFiles::provision(&root, store.uuid()).unwrap();
        let guard = owner.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        let catalog = factory_defaults::Catalog::load().unwrap();
        let sections = catalog.site_sections().map(|(kind, fields)| {
            let binding = ResourceBinding {
                id: next_id(),
                scope,
                kind,
            };
            let mut fields = fields.clone();
            if kind == ResourceKind::Radio {
                fields["duplex_mode"] = json!("full");
            }
            (binding, fields)
        });
        let revision = next_id().to_string();
        let mut seed = seed_manifest(site, &revision, sections).unwrap();
        if with_port {
            let id = next_id();
            let binding = ResourceBinding {
                id,
                scope: ResourceScope::Port(id),
                kind: ResourceKind::Metadata,
            };
            let bytes = json!({
                "id": id.to_string(), "kind": "metadata", "key": "operator",
                "configuration":{"name":"Operator port","inherit_from":"site","enabled":false},
            })
            .to_string()
            .into_bytes();
            let rows = seed
                .manifest
                .registry()
                .bindings()
                .map(|binding| (binding, seed.manifest.reference(binding.id).cloned()));
            let port = (
                binding,
                Some(ObjectReference::new(
                    revision.parse().unwrap(),
                    hash(&bytes),
                )),
            );
            seed.manifest = PublicManifest::new(
                revision.parse().unwrap(),
                revision.parse().unwrap(),
                site,
                &[(id, PortKey::new("operator"))],
                rows.chain([port]),
            )
            .unwrap();
            seed.objects.push((id, bytes));
        }
        let objects = seed
            .objects
            .iter()
            .map(|(id, bytes)| (*id, bytes.as_slice()))
            .collect::<Vec<_>>();
        tx.commit(
            Admission::Provision { store },
            &tx.inventory().unwrap(),
            &seed.manifest,
            &objects,
            next_id(),
        )
        .unwrap();

        let interrupted = tx.inspect().unwrap();
        if with_port {
            assert_eq!(
                initial_publication(&interrupted),
                Err(MaintenanceError::Conflict)
            );
            return;
        }
        assert_eq!(
            initial_publication(&interrupted),
            Ok(&interrupted.state.desired)
        );
        tx.reconcile().unwrap();
        let completed = tx.inspect().unwrap();
        assert!(completed.state.journal.is_none());
        assert_eq!(completed.state.desired, interrupted.state.desired);
        let bytes = fs::read(root.join("working/site/radio.json")).unwrap();
        assert_eq!(
            rptadv_json::decode_value(&bytes).unwrap()["configuration"]["duplex_mode"],
            "full"
        );
    }

    #[test]
    fn seed_is_single_port_and_has_only_portable_site_configuration() {
        let id = |last| {
            format!("00000000-0000-4000-8000-{last:012}")
                .parse()
                .unwrap()
        };
        let site = id(1);
        let revision = id(2);
        let catalog = factory_defaults::Catalog::load().unwrap();
        let sections = catalog
            .site_sections()
            .enumerate()
            .map(|(index, (kind, fields))| {
                let scope = ResourceScope::Site(site);
                let binding = ResourceBinding {
                    id: id(index + 3),
                    scope,
                    kind,
                };
                (binding, fields.clone())
            });
        let seed = seed_manifest(site, &revision.to_string(), sections).unwrap();
        let registry = seed.manifest.registry();
        let captures = seed
            .objects
            .iter()
            .map(|(id, json)| CapturedResource {
                binding: registry.by_id(*id).unwrap(),
                json,
            })
            .collect::<Vec<_>>();
        let candidate = ModularCandidate::assemble(registry, &captures).unwrap();
        assert!(!candidate.multiport());
        assert!(candidate.warnings().is_empty());
        assert!(registry.port_keys().next().is_none());
        assert!(registry.members().is_empty());
        assert!(!registry.bindings().any(|b| matches!(
            b.kind,
            ResourceKind::Allstarlink | ResourceKind::Echolink | ResourceKind::PhonePatch
        )));
        let radio = candidate.resolve_radio_profiles().unwrap();
        assert!(radio.site_warnings().is_empty());
        let link = radio
            .site()
            .processing
            .link
            .as_ref()
            .unwrap()
            .public_fields();
        assert_eq!(link["agc"]["enabled"], true);
        assert_eq!(link["peak_limiter"]["enabled"], true);
        assert_eq!(link["peak_limiter"]["ceiling_dbfs"].as_f64(), Some(-10.5));
        assert_eq!(
            link["compressor"]["mid"]["makeup_gain_db"].as_f64(),
            Some(5.0)
        );
        assert_eq!(radio.site().signals.tx.hang_ms, 0);
        assert_eq!(radio.site().signals.tx.settle_ms, 0);
    }
}

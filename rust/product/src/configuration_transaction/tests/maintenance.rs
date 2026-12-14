//! Actual guarded files: retention, backup bytes, offline proof and stale plans.
use super::*;
use crate::configuration_transaction::maintenance::{Maintenance, MaintenanceError};
use rptadv_peer_support::working_files::immutable::ImmutableTarget;

fn offline(
    fixture: &Fixture,
) -> (
    WorkingFiles,
    rptadv_peer_support::working_files::WriterLease,
) {
    let store = WorkingFiles::open(&fixture.0).unwrap();
    let lease = store.try_writer_lease().unwrap();
    (store, lease)
}

#[test]
fn matching_selector_digest_cannot_confirm_a_different_store() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let selected = tx.inspect().unwrap();
    let mut crossed = tx.inspect().unwrap();
    let selector = fs::read(fixture.0.join("state.json")).unwrap();
    assert_eq!(selected.check_activation(&crossed), Ok(()));

    // Preserve the captured digest and switch only the supplied store owner.
    crossed.state.store = SITE.parse().unwrap();
    assert_ne!(selected.state.store, crossed.state.store);
    assert_eq!(
        selected.check_activation(&crossed),
        Err(TransactionError::Conflict)
    );
    assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), selector);
    tx.record_activation(&selected, Activation::Confirmed)
        .unwrap();
    assert_eq!(
        tx.inspect().unwrap().state.activation,
        Activation::Confirmed
    );
}

#[test]
fn offline_gc_waits_for_confirmation_of_the_visible_activation_receipt() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let selected = tx.inspect().unwrap();
    let lease = store.provisioning_writer_lease().unwrap();
    let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let eligible = maintenance
        .plan_gc(lease)
        .unwrap()
        .paths()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let interrupted = |point| {
        if point == Boundary::FinalSync {
            Err(TransactionError::DurabilityUnknown)
        } else {
            Ok(())
        }
    };
    let failed = Transaction::new(&guard, LIMITS)
        .with_checkpoint(&interrupted)
        .record_activation(&selected, Activation::RecoveryRequired)
        .unwrap_err();
    assert_eq!(failed.error, TransactionError::DurabilityUnknown);
    let visible = tx.inspect().unwrap();
    assert_eq!(visible.state.activation, Activation::RecoveryRequired);
    assert!(visible.bookkeeping_fault);
    let selector = fs::read(fixture.0.join("state.json")).unwrap();
    assert_eq!(
        maintenance.plan_gc(lease).err(),
        Some(MaintenanceError::Conflict)
    );
    assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), selector);

    tx.record_activation(&visible, Activation::RecoveryRequired)
        .unwrap();
    assert!(!tx.inspect().unwrap().bookkeeping_fault);
    assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), selector);
    assert_eq!(
        maintenance
            .plan_gc(lease)
            .unwrap()
            .paths()
            .collect::<Vec<_>>(),
        eligible
    );
}

#[test]
fn verified_backup_preserves_exact_graph_without_writer_downtime() {
    let (fixture, store) = Fixture::new();
    {
        let guard = store.try_edit().unwrap();
        first(&Transaction::new(&guard, LIMITS));
    }
    drop(store);
    let (store, writer) = offline(&fixture);
    let guard = store.try_edit().unwrap();
    let m = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let backup = m.capture().unwrap();
    assert_eq!(backup.state().desired.manifest.as_str(), "first");
    assert_eq!(backup.artifacts().count(), 2);
    for (path, bytes) in backup.artifacts() {
        assert_eq!(fs::read(fixture.0.join(path)).unwrap(), bytes);
    }
    assert!(backup.required_keys().is_empty());
    assert_eq!(store.try_writer_lease().unwrap_err(), CaptureError::Busy);
    drop(writer);
}

#[test]
fn backup_limits_account_for_both_saved_and_active_graphs() {
    let (_fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let active = tx.inspect().unwrap();
    let (manifest, bytes) = prepared("second");
    tx.commit(
        Admission::Save {
            state: active.digest,
        },
        &tx.inventory().unwrap(),
        &manifest,
        &[(SITE.parse().unwrap(), &bytes)],
        "3f08c9e7-d5a2-4881-b210-ef9a96d59db2".parse().unwrap(),
    )
    .unwrap();
    tx.reconcile().unwrap();
    let capture = |limits| Maintenance::new(&guard, STORE.parse().unwrap(), limits).capture();
    let backup = capture(LIMITS).unwrap();
    assert_eq!(backup.state().desired.manifest.as_str(), "second");
    assert!(backup.artifacts().count() > 2);

    let state = guard.read_state(LIMITS.max_file_bytes).unwrap();
    let exact = CaptureLimits {
        max_paths: backup.artifacts().count(),
        max_total_bytes: state.as_ref().unwrap().len() as u64
            + backup
                .artifacts()
                .map(|(_, bytes)| bytes.len() as u64)
                .sum::<u64>(),
        ..LIMITS
    };
    assert_eq!(capture(exact).unwrap().digest(), backup.digest());
    for limits in [
        // Each revision fits with its own manifest and metadata object.
        CaptureLimits {
            max_paths: 2,
            ..exact
        },
        CaptureLimits {
            max_paths: exact.max_paths - 1,
            ..exact
        },
        CaptureLimits {
            max_total_bytes: exact.max_total_bytes - 1,
            ..exact
        },
    ] {
        assert_eq!(capture(limits).err(), Some(MaintenanceError::Limits));
    }
    assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), state);
}
#[test]
fn backup_retry_repairs_the_same_snapshot_and_preserves_it_after_a_new_save() {
    use crate::configuration_transaction::maintenance::execute_test_request;

    let (source, store) = Fixture::new();
    first(&Transaction::new(&store.try_edit().unwrap(), LIMITS));
    let (destination, owner) = Fixture::new();
    drop(owner);
    let request = serde_json::json!({
        "store_root": source.0, "store_uuid": STORE, "other_root": destination.0
    });
    let backup = || execute_test_request(3, &request, None);
    let original = backup().unwrap();
    assert_eq!(original["desired_revision"], "first");
    assert_eq!(original["last_known_good_revision"], "first");
    let pointer = destination.0.join("state.json");
    let selected = fs::read(&pointer).unwrap();
    // The destination already contains the requested bytes. A mismatched
    // externally pinned store UUID must still prevent publication.
    let captured = {
        let guard = store.try_edit().unwrap();
        Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS)
            .capture()
            .unwrap()
    };
    for (expected, result) in [(SITE, Err(MaintenanceError::InvalidGraph)), (STORE, Ok(()))] {
        let owner = WorkingFiles::open(&destination.0)
            .unwrap()
            .with_identity(expected.parse().unwrap());
        let lease = owner.try_writer_lease().unwrap();
        let guard = owner.try_edit().unwrap();
        assert_eq!(captured.write_to(&guard, &lease), result);
        assert_eq!(fs::read(&pointer).unwrap(), selected);
    }
    let object = destination.0.join(format!("objects/{SITE}/first.json"));
    fs::remove_file(&object).unwrap();
    fs::create_dir(&object).unwrap();
    assert_eq!(backup(), Err(MaintenanceError::InvalidGraph));
    assert!(object.is_dir());
    assert_eq!(fs::read(&pointer).unwrap(), selected);
    fs::remove_dir(&object).unwrap();
    destination.put("working/site/metadata.json", b"local draft");
    assert_eq!(backup().unwrap(), original);
    assert_eq!(fs::read(&object).unwrap(), prepared("first").1);
    assert_eq!(fs::read(&pointer).unwrap(), selected);

    {
        let guard = store.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        let (manifest, bytes) = prepared("second");
        tx.commit(
            Admission::Save {
                state: tx.inspect().unwrap().digest,
            },
            &tx.inventory().unwrap(),
            &manifest,
            &[(SITE.parse().unwrap(), &bytes)],
            "3f08c9e7-d5a6-4881-b210-ef9a96d59db2".parse().unwrap(),
        )
        .unwrap();
        tx.reconcile().unwrap();
    }
    assert_eq!(backup(), Err(MaintenanceError::Conflict));
    assert_eq!(fs::read(pointer).unwrap(), selected);
    assert_eq!(fs::read(object).unwrap(), prepared("first").1);
    assert!(!destination.0.join("manifests/second.json").exists());
    assert!(
        !destination
            .0
            .join(format!("objects/{SITE}/second.json"))
            .exists()
    );
    assert_eq!(
        fs::read(destination.0.join("working/site/metadata.json")).unwrap(),
        b"local draft"
    );

    let (fresh, owner) = Fixture::new();
    drop(owner);
    let request = serde_json::json!({
        "store_root": source.0, "store_uuid": STORE, "other_root": fresh.0,
    });
    let new = execute_test_request(3, &request, None).unwrap();
    assert_eq!(new["desired_revision"], "second");
    assert_eq!(new["last_known_good_revision"], "first");
}

#[test]
fn gc_deletes_only_registered_unreachable_artifacts_and_rechecks_selector() {
    let (fixture, store) = Fixture::new();
    {
        let guard = store.try_edit().unwrap();
        first(&Transaction::new(&guard, LIMITS));
        fix1_orphan(&guard, "orphan");
    }
    drop(store);
    fixture.put("objects/unregistered.txt", b"third-party");
    fixture.put("manifests/.editor-backup", b"third-party");
    let (store, lease) = offline(&fixture);
    let guard = store.try_edit().unwrap();
    let m = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let plan = m.plan_gc(&lease).unwrap();
    assert!(plan.paths().any(|p| p == "manifests/orphan.json"));
    assert!(plan.paths().any(|p| p.ends_with("/orphan.json")));
    let tx = Transaction::new(&guard, LIMITS);
    tx.record_activation(&tx.inspect().unwrap(), Activation::Failed)
        .unwrap();
    assert_eq!(m.collect(&lease, &plan), Err(MaintenanceError::Conflict));
    assert!(fixture.0.join("manifests/orphan.json").exists());
    let plan = m.plan_gc(&lease).unwrap();
    let loose = format!("objects/{SITE}/unreferenced.json");
    fixture.put(&loose, b"unreferenced immutable bytes");
    assert_eq!(m.collect(&lease, &plan), Err(MaintenanceError::Conflict));
    let plan = m.plan_gc(&lease).unwrap();
    assert!(!plan.paths().any(|path| path == loose));
    fs::remove_file(fixture.0.join(&loose)).unwrap();
    assert_eq!(m.collect(&lease, &plan), Err(MaintenanceError::Conflict));
    fixture.put(&loose, b"unreferenced immutable bytes");

    let orphan = format!("objects/{SITE}/orphan.json");
    let original = fs::read(fixture.0.join(&orphan)).unwrap();
    fixture.put(&orphan, b"replacement after planning");
    assert_eq!(m.collect(&lease, &plan), Err(MaintenanceError::Conflict));
    assert_eq!(
        fs::read(fixture.0.join(&orphan)).unwrap(),
        b"replacement after planning"
    );
    assert!(fixture.0.join("manifests/orphan.json").exists());
    assert!(
        guard
            .read_maintenance(LIMITS.max_file_bytes)
            .unwrap()
            .is_none()
    );
    fixture.put(&orphan, &original);
    m.collect(&lease, &plan).unwrap();
    assert!(fixture.0.join(loose).exists());
    assert!(!fixture.0.join(orphan).exists());
    assert!(!fixture.0.join("manifests/orphan.json").exists());
    assert!(fixture.0.join("manifests/first.json").exists());
    assert_eq!(
        fs::read(fixture.0.join("objects/unregistered.txt")).unwrap(),
        b"third-party"
    );
    assert!(fixture.0.join("manifests/.editor-backup").exists());
}

#[test]
fn ordinary_writer_checks_the_store_and_preserves_a_protected_maintenance_receipt() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);

    let id = STORE.parse().unwrap();
    let wrong = SITE.parse().unwrap();
    assert_eq!(
        tx.ordinary_writer_admission(wrong),
        Err(TransactionError::StorageFault)
    );

    let selector = fs::read(fixture.0.join("state.json")).unwrap();
    let mut with_extension: serde_json::Value = serde_json::from_slice(&selector).unwrap();
    with_extension["future_field"] = serde_json::json!(true);
    let with_extension = serde_json::to_vec(&with_extension).unwrap();
    assert!(
        !StatePointer::decode(&with_extension)
            .unwrap()
            .warnings
            .is_empty()
    );
    fixture.put("state.json", &with_extension);
    assert_eq!(tx.ordinary_writer_admission(id), Ok(()));
    assert_eq!(
        fs::read(fixture.0.join("state.json")).unwrap(),
        with_extension
    );
    fixture.put("state.json", &selector);

    let lease = store.provisioning_writer_lease().unwrap();
    let maintenance = Maintenance::new(&guard, id, LIMITS);
    let plan = maintenance.plan_gc(lease).unwrap();
    maintenance.collect(lease, &plan).unwrap();
    let receipt = fs::read(fixture.0.join("maintenance.json")).unwrap();
    let mut moved = StatePointer::decode(&selector).unwrap().value;
    moved.store = wrong;
    for rejected in [
        with_extension,
        moved.encode().unwrap(),
        b"invalid selector".to_vec(),
    ] {
        fixture.put("state.json", &rejected);
        assert_eq!(
            tx.ordinary_writer_admission(id),
            Err(TransactionError::StorageFault)
        );
        assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), rejected);
        assert_eq!(
            fs::read(fixture.0.join("maintenance.json")).unwrap(),
            receipt
        );
    }
    fixture.put("state.json", &selector);
    assert_eq!(tx.ordinary_writer_admission(id), Ok(()));
}

#[test]
fn garbage_collection_rejects_a_changed_or_unreadable_maintenance_receipt() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let lease = store.provisioning_writer_lease().unwrap();
    let id = STORE.parse().unwrap();
    let maintenance = Maintenance::new(&guard, id, LIMITS);
    let plan = maintenance.plan_gc(lease).unwrap();
    maintenance.collect(lease, &plan).unwrap();
    let path = fixture.0.join("maintenance.json");
    let receipt = fs::read(&path).unwrap();
    let state = guard.read_state(LIMITS.max_file_bytes).unwrap();
    let document: serde_json::Value = serde_json::from_slice(&receipt).unwrap();
    let terminal = document["final_state"].as_str().unwrap();
    let before = maintenance.capture().unwrap().digest();
    let write_key = KeyId::new("example").unwrap();
    let directories = document["working"]["directories"].as_array().unwrap().len();
    let survivors = document["gc"]["survivors"].as_array().unwrap().len();
    assert!(directories > 0 && directories < survivors);
    for limits in [
        CaptureLimits {
            max_paths: directories - 1,
            ..LIMITS
        },
        CaptureLimits {
            max_paths: survivors - 1,
            ..LIMITS
        },
        CaptureLimits {
            max_total_bytes: receipt.len() as u64 - 1,
            ..LIMITS
        },
        CaptureLimits {
            max_file_bytes: terminal.len() as u64 - 1,
            ..LIMITS
        },
    ] {
        assert_eq!(
            Maintenance::new(&guard, id, limits).retain(lease, before, &[], &write_key),
            Err(MaintenanceError::Limits)
        );
        assert_eq!(fs::read(&path).unwrap(), receipt);
        assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), state);
    }

    let mut moved = document.clone();
    let mut pointer = StatePointer::decode(terminal.as_bytes()).unwrap().value;
    pointer.store = "31271e86-b1d8-490a-b576-008d69fa0430".parse().unwrap();
    moved["final_state"] = serde_json::json!(String::from_utf8(pointer.encode().unwrap()).unwrap());
    for edited in [
        serde_json::to_vec_pretty(&document).unwrap(),
        serde_json::to_vec(&moved).unwrap(),
    ] {
        fs::write(&path, edited).unwrap();
        assert_eq!(
            maintenance.collect(lease, &plan),
            Err(MaintenanceError::InvalidGraph)
        );
        assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), state);
    }

    let saved = fixture.0.join("maintenance-receipt-copy");
    fs::rename(&path, &saved).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(
        maintenance.collect(lease, &plan),
        Err(MaintenanceError::InvalidGraph)
    );
    fs::remove_dir(&path).unwrap();
    fs::rename(saved, &path).unwrap();
    fs::write(&path, &receipt).unwrap();
    maintenance.collect(lease, &plan).unwrap();
    assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), state);
}

#[test]
fn gc_requires_an_archived_journal_to_match_its_store_and_graph() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    first(&Transaction::new(&guard, LIMITS));
    let lease = store.provisioning_writer_lease().unwrap();
    let m = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let path = format!("journals/{JOURNAL}.json");
    let original = fs::read(fixture.0.join(&path)).unwrap();
    let journal: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let selector = guard.read_state(LIMITS.max_file_bytes).unwrap();
    for (field, value) in [
        ("/id", SITE.to_owned()),
        ("/store_uuid", SITE.to_owned()),
        ("/target_working_sha256", "ff".repeat(32)),
        ("/changes/0/target/sha256", "ff".repeat(32)),
    ] {
        let mut changed = journal.clone();
        *changed.pointer_mut(field).unwrap() = value.into();
        let bytes = serde_json::to_vec(&changed).unwrap();
        fixture.put(&path, &bytes);
        assert_eq!(
            m.plan_gc(lease).err(),
            Some(MaintenanceError::InvalidGraph),
            "{field}"
        );
        assert_eq!(fs::read(fixture.0.join(&path)).unwrap(), bytes);
        assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), selector);
    }
    fixture.put(&path, &original);

    fix1_orphan(&guard, "archived");
    let manifest_path = "manifests/archived.json";
    let object_path = format!("objects/{SITE}/archived.json");
    let manifest = fs::read(fixture.0.join(manifest_path)).unwrap();
    let object = fs::read(fixture.0.join(&object_path)).unwrap();
    let mut annotated: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    annotated["future_archive_annotation"] = serde_json::json!("preserve");
    let annotated = serde_json::to_vec(&annotated).unwrap();
    let mut oversized = manifest.clone();
    oversized.resize(LIMITS.max_file_bytes as usize + 1, b' ');
    let (_, other_revision) = prepared("different-revision");

    for (file, original, replacement) in [
        (manifest_path, &manifest, &annotated),
        (manifest_path, &manifest, &oversized),
        (object_path.as_str(), &object, &other_revision),
    ] {
        fixture.put(file, replacement);
        assert_eq!(
            m.plan_gc(lease).err(),
            Some(MaintenanceError::InvalidGraph),
            "{file}"
        );
        assert_eq!(
            fs::read(fixture.0.join(file)).unwrap().as_slice(),
            replacement.as_slice()
        );
        assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), selector);
        fixture.put(file, original);
    }
    let plan = m.plan_gc(lease).unwrap();
    assert!(plan.paths().any(|candidate| candidate == path));
    m.collect(lease, &plan).unwrap();
    assert!(!fixture.0.join(path).exists());
    assert!(!fixture.0.join(manifest_path).exists());
    assert!(!fixture.0.join(object_path).exists());
    assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), selector);
    assert_eq!(
        m.capture().unwrap().state().desired.manifest.as_str(),
        "first"
    );
}
#[test]
fn corrupt_history_unknown_graph_and_wrong_root_proof_preserve_bytes() {
    let (fixture, store) = Fixture::new();
    {
        let guard = store.try_edit().unwrap();
        first(&Transaction::new(&guard, LIMITS));
    }
    drop(store);
    let (other, other_store) = Fixture::new();
    drop(other_store);
    let (_, wrong) = offline(&other);
    let (store, lease) = offline(&fixture);
    let guard = store.try_edit().unwrap();
    let m = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    assert_eq!(m.plan_gc(&wrong).err(), Some(MaintenanceError::Conflict));
    fixture.put("manifests/corrupt.json", b"{}");
    assert_eq!(
        m.plan_gc(&lease).err(),
        Some(MaintenanceError::InvalidGraph)
    );
    assert_eq!(
        fs::read(fixture.0.join("manifests/corrupt.json")).unwrap(),
        b"{}"
    );
    assert_eq!(
        Maintenance::new(&guard, SITE.parse().unwrap(), LIMITS)
            .capture()
            .err(),
        Some(MaintenanceError::InvalidGraph)
    );
}

#[test]
fn ordinary_save_and_activation_preserve_explicit_recovery_roots() {
    let (_fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let selected = tx.inspect().unwrap();
    let mut state = selected.state.clone();
    state.retained_recovery = vec![state.desired.clone()];
    guard
        .replace_state(
            Some(selected.digest.as_bytes()),
            &state.encode().unwrap(),
            10000,
        )
        .unwrap();
    let selected = tx.inspect().unwrap();
    let (manifest, bytes) = prepared("second");
    tx.commit(
        Admission::Save {
            state: selected.digest,
        },
        &tx.inventory().unwrap(),
        &manifest,
        &[(SITE.parse().unwrap(), &bytes)],
        rptadv_peer_support::working_files::transaction::new_identity()
            .unwrap()
            .to_string()
            .parse()
            .unwrap(),
    )
    .unwrap();
    tx.reconcile().unwrap();
    tx.record_activation(&tx.inspect().unwrap(), Activation::Confirmed)
        .unwrap();
    assert_eq!(
        tx.inspect().unwrap().state.retained_recovery,
        state.retained_recovery
    );
}

#[test]
fn explicit_history_blocks_gc_until_forget_and_gc_retries_after_unlink_fault() {
    let (f, store) = Fixture::new();
    {
        let guard = store.try_edit().unwrap();
        first(&Transaction::new(&guard, LIMITS));
        let (old, bytes) = prepared("history");
        guard
            .install_immutable(
                &ImmutableTarget::public_object(SITE, "history").unwrap(),
                &bytes,
                ArtifactLimits {
                    max_file_bytes: 10000,
                    max_path_bytes: 256,
                },
            )
            .unwrap();
        guard
            .install_immutable(
                &ImmutableTarget::manifest("history").unwrap(),
                &old.encode(),
                ArtifactLimits {
                    max_file_bytes: 10000,
                    max_path_bytes: 256,
                },
            )
            .unwrap();
    }
    drop(store);
    let (store, lease) = offline(&f);
    let guard = store.try_edit().unwrap();
    let m = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let (old, _) = prepared("history");
    let reference = ManifestRef {
        manifest: old.id().clone(),
        revision: old.revision().clone(),
        sha256: hash(&old.encode()),
    };
    // Seed explicit roots through the keyless low-level fixture. The real-key child
    // separately checks the production retain/forget write-policy boundary.
    let tx = Transaction::new(&guard, LIMITS);
    let selected = tx.inspect().unwrap();
    let mut state = selected.state;
    state.retained_recovery = vec![reference];
    guard
        .replace_state(
            Some(selected.digest.as_bytes()),
            &state.encode().unwrap(),
            10000,
        )
        .unwrap();
    assert!(
        !m.plan_gc(&lease)
            .unwrap()
            .paths()
            .any(|p| p == "manifests/history.json")
    );
    let selected = tx.inspect().unwrap();
    state.retained_recovery.clear();
    guard
        .replace_state(
            Some(selected.digest.as_bytes()),
            &state.encode().unwrap(),
            10000,
        )
        .unwrap();
    let plan = m.plan_gc(&lease).unwrap();
    let fail = |point| {
        if point == Boundary::Garbage {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert!(
        Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS)
            .with_checkpoint(&fail)
            .collect(&lease, &plan)
            .is_err()
    );
    m.collect(&lease, &plan).unwrap();
    m.collect(&lease, &plan).unwrap();
    assert!(!f.0.join("manifests/history.json").exists());
    assert!(f.0.join("manifests/first.json").exists());
}
#[test]
fn initializer_leaves_interrupted_custom_publications_to_their_owner() {
    use crate::configuration_transaction::maintenance::execute_test_request;

    if super::private::maintenance::fix1_keys(
        "configuration_transaction::tests::maintenance::initializer_leaves_interrupted_custom_publications_to_their_owner",
    ) {
        return;
    }
    let (fixture, owner) = Fixture::new();
    let mut provisioning = Some(owner);
    let request =
        serde_json::json!({"store_root":fixture.0, "store_uuid":STORE, "write_key_id":"example"});
    let working = fixture.0.join("working/site/metadata.json");
    let mut previous = None;
    for (revision, journal) in [
        ("c26b40c5-7b60-4f35-b737-aca9ac00fbf7", JOURNAL),
        ("custom-save", "3f08c9e7-d5a6-4881-b210-ef9a96d59db2"),
    ] {
        let (manifest, bytes) = prepared(revision);
        {
            let store = provisioning
                .take()
                .unwrap_or_else(|| WorkingFiles::open(&fixture.0).unwrap());
            let guard = store.try_edit().unwrap();
            let tx = Transaction::new(&guard, LIMITS);
            let admission = if previous.is_none() {
                Admission::Provision {
                    store: STORE.parse().unwrap(),
                }
            } else {
                Admission::Save {
                    state: tx.inspect().unwrap().digest,
                }
            };
            tx.commit(
                admission,
                &tx.inventory().unwrap(),
                &manifest,
                &[(SITE.parse().unwrap(), &bytes)],
                journal.parse().unwrap(),
            )
            .unwrap();
        }
        let selector = fixture.0.join("state.json");
        let journal = fixture.0.join(format!("journals/{journal}.json"));
        let selected_bytes = fs::read(&selector).unwrap();
        let journal_bytes = fs::read(&journal).unwrap();
        assert_eq!(
            execute_test_request(7, &request, None),
            Err(MaintenanceError::Conflict)
        );
        assert_eq!(fs::read(selector).unwrap(), selected_bytes);
        assert_eq!(fs::read(journal).unwrap(), journal_bytes);
        match &previous {
            None => assert!(!working.exists()),
            Some(expected) => assert_eq!(&fs::read(&working).unwrap(), expected),
        }

        let store = WorkingFiles::open(&fixture.0).unwrap();
        let guard = store.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        tx.reconcile().unwrap();
        assert_eq!(fs::read(&working).unwrap(), bytes);
        let selected = tx.inspect().unwrap();
        assert_eq!(selected.state.desired.revision.as_str(), revision);
        assert!(selected.state.journal.is_none());
        tx.record_activation(&selected, Activation::Confirmed)
            .unwrap();
        previous = Some(bytes);
    }
}

#[test]
fn restore_preflights_conflicts_and_replays_a_fresh_pending_revision() {
    // A public-only restore also needs a delivered write key before immutable preflight.
    if super::private::maintenance::fix1_keys(
        "configuration_transaction::tests::maintenance::restore_preflights_conflicts_and_replays_a_fresh_pending_revision",
    ) {
        return;
    }
    let (source, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    first(&Transaction::new(&guard, LIMITS));
    let backup = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS)
        .capture()
        .unwrap();
    let (destination, dstore) = Fixture::new();
    destination.put(
        &format!("objects/{SITE}/first.json"),
        b"conflicting immutable bytes",
    );
    let dguard = dstore.try_edit().unwrap();
    let proof = dstore.provisioning_writer_lease().unwrap();
    let dm = Maintenance::new(&dguard, STORE.parse().unwrap(), LIMITS);
    let working = digest(&Transaction::new(&dguard, LIMITS).inventory().unwrap());
    assert_eq!(
        dm.prepare_restore(
            proof,
            backup,
            None,
            working,
            &KeyId::new("example").unwrap()
        )
        .err(),
        Some(MaintenanceError::Conflict)
    );
    assert!(dguard.read_state(10000).unwrap().is_none());
    assert_eq!(
        fs::read(destination.0.join(format!("objects/{SITE}/first.json"))).unwrap(),
        b"conflicting immutable bytes"
    );

    let (clean, clean_store) = Fixture::new();
    let clean_guard = clean_store.try_edit().unwrap();
    let lease = clean_store.provisioning_writer_lease().unwrap();
    let maintenance = Maintenance::new(&clean_guard, STORE.parse().unwrap(), LIMITS);
    let tx = Transaction::new(&clean_guard, LIMITS);
    let backup = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS)
        .capture()
        .unwrap();
    let key = KeyId::new("example").unwrap();
    let plan = maintenance
        .prepare_restore(lease, backup, None, digest(&tx.inventory().unwrap()), &key)
        .unwrap();
    let restored = maintenance.restore(lease, &plan).unwrap();
    assert_eq!(restored.activation, Activation::Pending);
    assert!(restored.journal.is_none());
    let selected = tx.inspect().unwrap();
    let receipt_path = clean.0.join("maintenance.json");
    let restore_receipt = fs::read(&receipt_path).unwrap();

    // Keeping the same recovery pins completes another request without changing the selected revision.
    maintenance
        .retain(lease, selected.digest, &restored.retained_recovery, &key)
        .unwrap();
    assert_eq!(tx.inspect().unwrap().digest, selected.digest);
    assert_eq!(maintenance.restore(lease, &plan).unwrap(), restored);
    assert_eq!(tx.inspect().unwrap().digest, selected.digest);

    maintenance
        .retain(lease, selected.digest, &restored.retained_recovery, &key)
        .unwrap();
    let receipt_changed = std::cell::Cell::new(false);
    let checkpoint = |boundary| {
        if boundary == Boundary::RestoreReservationRecheck {
            fs::write(&receipt_path, &restore_receipt).unwrap();
            receipt_changed.set(true);
        }
        assert_ne!(boundary, Boundary::Objects);
        Ok(())
    };
    let restored_at_reservation = Maintenance::new(&clean_guard, STORE.parse().unwrap(), LIMITS)
        .with_checkpoint(&checkpoint)
        .restore(lease, &plan)
        .unwrap();
    assert!(receipt_changed.get());
    assert_eq!(restored_at_reservation, restored);
    assert_eq!(tx.inspect().unwrap().digest, selected.digest);
    assert_eq!(
        fs::read(clean.0.join("working/site/metadata.json")).unwrap(),
        fs::read(source.0.join("working/site/metadata.json")).unwrap()
    );
}

#[test]
fn export_public_fixture_for_the_actual_dynamic_client() {
    use std::os::unix::fs::FileTypeExt;
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    first(&Transaction::new(&guard, LIMITS));
    let backup = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS)
        .capture()
        .unwrap();
    assert_eq!(backup.artifacts().count(), 2);
    assert_eq!(
        fs::read(fixture.0.join("working/site/metadata.json")).unwrap(),
        prepared("first").1
    );
    if let Some(fifo) = std::env::var_os("TASK43_CLIENT_FIXTURE_FIFO") {
        assert!(fs::symlink_metadata(&fifo).unwrap().file_type().is_fifo());
        assert!(
            std::process::Command::new("tar")
                .args(["-czf"])
                .arg(&fifo)
                .arg("-C")
                .arg(&fixture.0)
                .arg(".")
                .status()
                .unwrap()
                .success()
        );
    }
}

// Fix-round1 registration fixtures use the real guarded immutable owner.
pub(super) fn fix1_orphan(guard: &EditGuard<'_>, revision: &str) -> ManifestRef {
    let (manifest, bytes) = prepared(revision);
    guard.prepare_object_parent(SITE.parse().unwrap()).unwrap();
    for (target, bytes) in [
        (
            ImmutableTarget::public_object(SITE, revision).unwrap(),
            bytes,
        ),
        (
            ImmutableTarget::manifest(revision).unwrap(),
            manifest.encode(),
        ),
    ] {
        guard
            .install_immutable(
                &target,
                &bytes,
                ArtifactLimits {
                    max_file_bytes: LIMITS.max_file_bytes,
                    max_path_bytes: LIMITS.max_path_bytes,
                },
            )
            .unwrap();
    }
    ManifestRef {
        manifest: manifest.id().clone(),
        revision: manifest.revision().clone(),
        sha256: hash(&manifest.encode()),
    }
}

#[test]
fn fix1_unknown_selector_cannot_authorize_gc_of_its_graph() {
    let (fixture, store) = Fixture::new();
    {
        let guard = store.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        first(&tx);
        let orphan = fix1_orphan(&guard, "future-history");
        // Prove this is a complete, otherwise-unselected registered graph.
        tx.load(&orphan).unwrap();
        let mut state = tx.inspect().unwrap().state;
        state.retained_recovery = vec![orphan];
        let mut raw: serde_json::Value = serde_json::from_slice(&state.encode().unwrap()).unwrap();
        raw["future_recovery_selector"] = raw["retained_recovery"][0].clone();
        raw["retained_recovery"] = serde_json::json!([]);
        fixture.put("state.json", &serde_json::to_vec(&raw).unwrap());
        assert!(!tx.inspect().unwrap().warnings.is_empty());
    }
    drop(store);
    let (store, lease) = offline(&fixture);
    let guard = store.try_edit().unwrap();
    let before = guard.read_state(10000).unwrap();
    let m = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    match m.plan_gc(&lease) {
        Err(MaintenanceError::InvalidGraph) => {}
        Err(error) => panic!("unexpected maintenance refusal: {error:?}"),
        Ok(plan) => {
            m.collect(&lease, &plan).unwrap();
        }
    }
    assert_eq!(guard.read_state(10000).unwrap(), before);
    assert!(
        fixture.0.join("manifests/future-history.json").exists(),
        "unknown selector authorized deleting its registered recovery graph"
    );
    assert_eq!(
        fs::read(
            fixture
                .0
                .join(format!("objects/{SITE}/future-history.json"))
        )
        .unwrap(),
        prepared("future-history").1
    );
}

#[test]
fn initializer_reports_a_late_site_name_edit_without_overwriting_it() {
    use crate::configuration_transaction::maintenance::execute_test_request;

    if super::private::maintenance::fix1_keys(
        "configuration_transaction::tests::maintenance::initializer_reports_a_late_site_name_edit_without_overwriting_it",
    ) {
        return;
    }
    let (fixture, _) = Fixture::new();
    let root = fixture.0.join("station");
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let working = root.join("working/site/metadata.json");
    let edit_name = |at| {
        if at == Boundary::Clean {
            let mut draft: serde_json::Value =
                serde_json::from_slice(&fs::read(&working).unwrap()).unwrap();
            draft["configuration"]["name"] = serde_json::json!("East relay");
            fs::write(&working, serde_json::to_vec(&draft).unwrap()).unwrap();
        }
        Ok(())
    };
    let request =
        serde_json::json!({"store_root":root,"store_uuid":STORE,"write_key_id":"example"});
    assert_eq!(
        execute_test_request(7, &request, Some(&edit_name)),
        Err(MaintenanceError::Conflict)
    );
    let draft: serde_json::Value = serde_json::from_slice(&fs::read(&working).unwrap()).unwrap();
    assert_eq!(draft["configuration"]["name"], "East relay");

    let store = WorkingFiles::open(&root).unwrap();
    let guard = store.try_edit().unwrap();
    let key = KeyId::new("example").unwrap();
    let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
    let selected = tx.inspect().unwrap();
    assert_eq!(selected.status, StartupStatus::ExternalEdit);
    let site = selected.desired.manifest().registry().site_id();
    let accepted = selected
        .desired
        .verified_objects()
        .find(|(id, _)| *id == site)
        .unwrap()
        .1;
    fs::write(&working, accepted).unwrap();
    let repaired = tx.inspect().unwrap();
    assert_eq!(repaired.digest, selected.digest);
    assert_eq!(repaired.status, StartupStatus::Interrupted);
    assert_eq!(repaired.state.activation, Activation::Pending);
}

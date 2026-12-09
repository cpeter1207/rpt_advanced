//! Regression cases from the first accepted-state review.
use super::*;
use rpt_advanced_core::config::resources::{PortKey, candidate::ResourceRegistry};
const NEXT: &str = "41000000-0000-4000-8000-000000000001";
const RESTORE: &str = "41000000-0000-4000-8000-000000000002";
const PORT1: &str = "42000000-0000-4000-8000-000000000001";
const PORT2: &str = "42000000-0000-4000-8000-000000000002";
const DEFAULT: &str = "43000000-0000-4000-8000-000000000001";

fn renamed(m: &PublicManifest, id: &str, revision: &str) -> PublicManifest {
    let mut v: serde_json::Value = serde_json::from_slice(&m.encode()).unwrap();
    v["id"] = id.into();
    v["revision"] = revision.into();
    PublicManifest::decode(v.to_string().as_bytes())
        .unwrap()
        .value
}
fn graph(
    revision: &str,
    ports: &[(&str, &str)],
    slot: Option<(ResourceKind, bool)>,
) -> (PublicManifest, Vec<(ResourceId, Vec<u8>)>) {
    let site: ResourceId = SITE.parse().unwrap();
    let (_, site_bytes) = prepared("base");
    let mut objects = Vec::new();
    let mut rows = Vec::new();
    let mut add = |b: ResourceBinding, bytes: Option<Vec<u8>>| {
        let r = bytes
            .as_ref()
            .map(|bytes| ObjectReference::new(revision.parse().unwrap(), hash(bytes)));
        if let Some(bytes) = bytes {
            objects.push((b.id, bytes));
        }
        rows.push((b, r));
    };
    add(
        ResourceBinding {
            id: site,
            scope: ResourceScope::Site(site),
            kind: ResourceKind::Metadata,
        },
        Some(site_bytes),
    );
    let mut keys = Vec::new();
    for &(id, key) in ports {
        let id = id.parse().unwrap();
        keys.push((id, PortKey::new(key)));
        let b = ResourceBinding {
            id,
            scope: ResourceScope::Port(id),
            kind: ResourceKind::Metadata,
        };
        add(b,Some(serde_json::json!({"id":id.to_string(),"kind":"metadata","key":key,"configuration":{"name":key,"inherit_from":"site"}}).to_string().into_bytes()));
    }
    if let Some((kind, present)) = slot {
        add(
            ResourceBinding {
                id: DEFAULT.parse().unwrap(),
                scope: ResourceScope::Site(site),
                kind,
            },
            present.then(|| {
                serde_json::json!({"id":DEFAULT,"kind":kind.as_str(),"configuration":{}})
                    .to_string()
                    .into_bytes()
            }),
        );
    }
    (
        PublicManifest::new(
            revision.parse().unwrap(),
            revision.parse().unwrap(),
            site,
            &keys,
            rows,
        )
        .unwrap(),
        objects,
    )
}
fn install(
    tx: &Transaction<'_, '_>,
    m: &PublicManifest,
    objects: &[(ResourceId, Vec<u8>)],
    admission: Admission,
    jid: &str,
) -> Result<StatePointer, TransactionError> {
    let borrowed: Vec<_> = objects.iter().map(|(id, b)| (*id, b.as_slice())).collect();
    tx.commit(
        admission,
        &tx.inventory().unwrap(),
        m,
        &borrowed,
        jid.parse().unwrap(),
    )
}
fn initial() -> Admission {
    Admission::Provision {
        store: STORE.parse().unwrap(),
    }
}
fn confirmed(tx: &Transaction<'_, '_>) {
    tx.reconcile().unwrap();
    tx.record_activation(&tx.inspect().unwrap(), Activation::Confirmed)
        .unwrap();
}

#[test]
fn first_publication_retries_after_object_and_working_path_limits() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let (manifest, objects) = graph("r", &[(PORT1, "north")], None);
    let submit = |limits| {
        install(
            &Transaction::new(&guard, limits),
            &manifest,
            &objects,
            initial(),
            JOURNAL,
        )
    };
    let largest = objects.iter().map(|(_, b)| b.len()).max().unwrap();
    let total: usize = objects.iter().map(|(_, b)| b.len()).sum();
    let before = guard.discover_artifacts(LIMITS).unwrap();
    for limits in [
        CaptureLimits {
            max_file_bytes: largest as u64 - 1,
            ..LIMITS
        },
        CaptureLimits {
            max_total_bytes: total as u64 - 1,
            ..LIMITS
        },
    ] {
        assert_eq!(submit(limits), Err(TransactionError::InvalidCandidate));
        assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), before);
    }

    let port_file = format!("ports/{PORT1}/metadata.json");
    assert_eq!(
        submit(CaptureLimits {
            max_path_bytes: port_file.len() - 1,
            ..LIMITS
        }),
        Err(TransactionError::InvalidCandidate)
    );
    assert!(guard.read_state(LIMITS.max_file_bytes).unwrap().is_none());
    let working = fixture.0.join("working").join(&port_file);
    assert!(!working.try_exists().unwrap());
    submit(LIMITS).unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    confirmed(&tx);
    assert_eq!(tx.inspect().unwrap().status, StartupStatus::Ready);
    let port = objects
        .iter()
        .find(|(id, _)| id.to_string() == PORT1)
        .unwrap();
    assert_eq!(fs::read(working).unwrap(), port.1);
}

#[test]
fn review_pointer_barrier_precedes_any_working_write_and_clean_acknowledgment() {
    let (fx, store) = Fixture::new();
    let g = store.try_edit().unwrap();
    let mut tx = Transaction::new(&g, LIMITS);
    let (m, o) = graph("initial", &[], None);
    let (replacement, bytes) = prepared("replacement");
    let objects = [(SITE.parse().unwrap(), bytes)];
    let reject_replacement = || {
        let tx = Transaction::new(&g, LIMITS);
        let state = g.read_state(LIMITS.max_file_bytes).unwrap();
        let artifacts = g.discover_artifacts(LIMITS).unwrap();
        assert_eq!(
            install(&tx, &replacement, &objects, initial(), NEXT),
            Err(TransactionError::Conflict)
        );
        assert_eq!(g.read_state(LIMITS.max_file_bytes).unwrap(), state);
        assert_eq!(g.discover_artifacts(LIMITS).unwrap(), artifacts);
    };
    let metadata = "working/site/metadata.json";
    let (_, offline) = prepared("offline");
    fx.put(metadata, &offline);
    reject_replacement();
    assert_eq!(fs::read(fx.0.join(metadata)).unwrap(), offline);
    fs::remove_file(fx.0.join(metadata)).unwrap();

    let desired = |p| {
        if p == Boundary::DesiredSync {
            Err(TransactionError::DurabilityUnknown)
        } else {
            Ok(())
        }
    };
    tx.boundary = Some(&desired);
    assert_eq!(
        install(&tx, &m, &o, initial(), JOURNAL),
        Err(TransactionError::DurabilityUnknown)
    );
    // The rename made the selector visible while the bootstrap marker still exists.
    assert!(g.bootstrap_identity().unwrap().is_some());
    assert_eq!(
        tx.inspect().unwrap().state.desired.revision.as_str(),
        "initial"
    );
    reject_replacement();
    let fail = |p| {
        if p == Boundary::PointerBarrier {
            Err(TransactionError::DurabilityUnknown)
        } else {
            Ok(())
        }
    };
    tx.boundary = Some(&fail);
    assert_eq!(tx.reconcile(), Err(TransactionError::DurabilityUnknown));
    assert!(!fx.0.join("working/site/metadata.json").exists());

    let selected = g.read_state(LIMITS.max_file_bytes).unwrap();
    let working = fx.0.join("working");
    let held = fx.0.join("offline-working");
    let interrupt_tree = |point| {
        if point == Boundary::PointerBarrier {
            fs::rename(&working, &held).unwrap();
        }
        Ok(())
    };
    tx.boundary = Some(&interrupt_tree);
    assert_eq!(tx.reconcile(), Err(TransactionError::StorageFault));
    assert_eq!(g.read_state(LIMITS.max_file_bytes).unwrap(), selected);
    assert!(!held.join("site/metadata.json").exists());
    fs::rename(&held, &working).unwrap();
    let clean = |p| {
        if p == Boundary::FinalSync {
            Err(TransactionError::DurabilityUnknown)
        } else {
            Ok(())
        }
    };
    tx.boundary = Some(&clean);
    assert_eq!(tx.reconcile(), Err(TransactionError::DurabilityUnknown));
    tx.boundary = Some(&fail);
    assert_eq!(tx.reconcile(), Err(TransactionError::DurabilityUnknown));
    tx.boundary = None;
    confirmed(&tx);
    assert!(g.bootstrap_identity().unwrap().is_none());
    reject_replacement();
    assert_eq!(fs::read(fx.0.join(metadata)).unwrap(), o[0].1);
}
#[test]
fn review_resume_initial_selection_after_journal_or_partial_layout() {
    let (fx, store) = Fixture::new();
    let (m, o) = graph("initial", &[], None);
    {
        let g = store.try_edit().unwrap();
        let mut tx = Transaction::new(&g, LIMITS);
        let fail = |p| {
            if p == Boundary::Journal {
                Err(TransactionError::StorageFault)
            } else {
                Ok(())
            }
        };
        tx.boundary = Some(&fail);
        assert_eq!(
            install(&tx, &m, &o, initial(), JOURNAL),
            Err(TransactionError::StorageFault)
        );
    }
    drop(store);
    let resumed = WorkingFiles::provision(&fx.0, STORE.parse().unwrap()).unwrap();
    let g = resumed.try_edit().unwrap();
    let tx = Transaction::new(&g, LIMITS);
    install(&tx, &m, &o, initial(), JOURNAL).unwrap();
    confirmed(&tx);
    drop(g);
    drop(resumed);
    fs::remove_file(fx.0.join("state.json")).unwrap();
    assert!(WorkingFiles::provision(&fx.0, STORE.parse().unwrap()).is_err());
}
#[test]
fn review_restore_supersedes_interrupted_journal_only_with_observed_working_bytes() {
    let (fx, store) = Fixture::new();
    let g = store.try_edit().unwrap();
    let tx = Transaction::new(&g, LIMITS);
    first(&tx);
    let old = tx.inspect().unwrap();
    let restore = renamed(old.desired.manifest(), "restore", "restore");
    let (second, bytes) = prepared("second");
    install(
        &tx,
        &second,
        &[(SITE.parse().unwrap(), bytes)],
        Admission::Save { state: old.digest },
        NEXT,
    )
    .unwrap();
    let previous = tx.inspect().unwrap();
    let stale = digest(&tx.inventory().unwrap());
    fx.put("working/site/metadata.json", b"third digest");
    assert_eq!(tx.reconcile(), Err(TransactionError::ExternalEdit));
    let admission = |working| Admission::Restore {
        state: previous.digest,
        working,
        retained: old.state.desired.clone(),
    };
    assert!(install(&tx, &restore, &[], admission(stale), RESTORE).is_err());
    assert_eq!(tx.inspect().unwrap().digest, previous.digest);
    install(
        &tx,
        &restore,
        &[],
        admission(digest(&tx.inventory().unwrap())),
        RESTORE,
    )
    .unwrap();
    assert_eq!(
        fs::read(fx.0.join("working/site/metadata.json")).unwrap(),
        b"third digest"
    );
    assert!(fx.0.join(format!("journals/{NEXT}.json")).exists());
    tx.reconcile().unwrap();
    assert_eq!(
        fs::read(fx.0.join("working/site/metadata.json")).unwrap(),
        prepared("first").1
    );
}
fn keys(reg: &ResourceRegistry) -> Vec<&str> {
    reg.port_keys().map(|(k, _)| k.as_str()).collect()
}
#[test]
fn garbage_planning_preserves_the_selected_port_when_registered_history_is_inconsistent() {
    use crate::configuration_transaction::maintenance::{Maintenance, MaintenanceError};
    use serde_json::{Value, json};

    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let (manifest, objects) = graph("initial", &[(PORT1, "north")], None);
    install(&tx, &manifest, &objects, initial(), JOURNAL).unwrap();
    confirmed(&tx);
    let lease = store.provisioning_writer_lease().unwrap();
    let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let archived = format!("journals/{JOURNAL}.json");
    let original = fs::read(fixture.0.join(&archived)).unwrap();
    let journal: Value = serde_json::from_slice(&original).unwrap();
    let selected = guard.read_state(LIMITS.max_file_bytes).unwrap();
    let metadata = fixture
        .0
        .join(format!("working/ports/{PORT1}/metadata.json"));
    let working = fs::read(&metadata).unwrap();
    let unchanged = || {
        assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), selected);
        assert_eq!(fs::read(&metadata).unwrap(), working);
    };

    let misplaced = "manifests/other.json";
    fixture.put(misplaced, &manifest.encode());
    assert_eq!(
        maintenance.plan_gc(lease).err(),
        Some(MaintenanceError::InvalidGraph)
    );
    unchanged();
    fs::remove_file(fixture.0.join(misplaced)).unwrap();

    let mut unrecognized = journal.clone();
    unrecognized["future_extension"] = json!(true);
    let mut removes_selected_port = journal;
    removes_selected_port["prune_directories"] = json!([format!("ports/{PORT1}")]);
    for record in [unrecognized, removes_selected_port] {
        let bytes = serde_json::to_vec(&record).unwrap();
        fixture.put(&archived, &bytes);
        assert_eq!(
            maintenance.plan_gc(lease).err(),
            Some(MaintenanceError::InvalidGraph)
        );
        assert_eq!(fs::read(fixture.0.join(&archived)).unwrap(), bytes);
        unchanged();
    }

    fixture.put(&archived, &original);
    let plan = maintenance.plan_gc(lease).unwrap();
    assert!(plan.paths().any(|path| path == archived));
    maintenance.collect(lease, &plan).unwrap();
    assert!(!fixture.0.join(archived).exists());
    unchanged();
}

#[test]
fn publication_reports_working_conflicts_separately_from_store_conflicts() {
    use TransactionError::{Conflict, DurabilityUnknown, ExternalEdit, StorageFault};

    for (error, store, working) in [
        (InstallError::Conflict, Conflict, ExternalEdit),
        (
            InstallError::DurabilityUnknown,
            DurabilityUnknown,
            DurabilityUnknown,
        ),
        (
            InstallError::Store(CaptureError::Changed),
            ExternalEdit,
            ExternalEdit,
        ),
        (
            InstallError::Store(CaptureError::Io),
            StorageFault,
            StorageFault,
        ),
        (InstallError::InvalidTarget, StorageFault, StorageFault),
        (InstallError::Limits, StorageFault, StorageFault),
        (InstallError::Io, StorageFault, StorageFault),
    ] {
        assert_eq!(write_error(error), store);
        assert_eq!(working_write_error(error), working);
    }
}

#[test]
fn current_publication_cannot_prune_a_port_in_its_target_manifest() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let (initial_manifest, initial_objects) = graph("initial", &[(PORT1, "north")], None);
    install(&tx, &initial_manifest, &initial_objects, initial(), JOURNAL).unwrap();
    confirmed(&tx);

    let old = tx.inspect().unwrap();
    let (next, objects) = graph("next", &[(PORT1, "north")], None);
    install(
        &tx,
        &next,
        &objects,
        Admission::Save { state: old.digest },
        NEXT,
    )
    .unwrap();
    let pending = tx.inspect().unwrap();
    let mut journal = pending.journal.unwrap();
    journal.prune_directories = vec![format!("ports/{PORT1}")];
    let altered_journal = journal
        .encode(LIMITS.max_paths, LIMITS.max_path_bytes)
        .unwrap();
    let mut selector = pending.state;
    selector.journal.as_mut().unwrap().sha256 = hash(&altered_journal);
    let altered_selector = selector.encode().unwrap();

    let journal_path = fixture.0.join(format!("journals/{NEXT}.json"));
    let selector_path = fixture.0.join("state.json");
    let original_journal = fs::read(&journal_path).unwrap();
    let original_selector = fs::read(&selector_path).unwrap();
    let port = fixture
        .0
        .join(format!("working/ports/{PORT1}/metadata.json"));
    let original_port = fs::read(&port).unwrap();
    fs::write(&journal_path, &altered_journal).unwrap();
    fs::write(&selector_path, &altered_selector).unwrap();

    assert!(matches!(tx.inspect(), Err(TransactionError::StorageFault)));
    assert_eq!(tx.reconcile(), Err(TransactionError::StorageFault));
    assert_eq!(fs::read(&port).unwrap(), original_port);
    assert_eq!(fs::read(&journal_path).unwrap(), altered_journal);
    assert_eq!(fs::read(&selector_path).unwrap(), altered_selector);

    fs::write(journal_path, original_journal).unwrap();
    fs::write(selector_path, original_selector).unwrap();
    confirmed(&tx);
    assert_eq!(fs::read(&port).unwrap(), original_port);
}

#[test]
fn review_port_order_survives_wire_and_reload_appends_in_token_path_order() {
    let (fx, store) = Fixture::new();
    let g = store.try_edit().unwrap();
    let tx = Transaction::new(&g, LIMITS);
    let (m, o) = graph("initial", &[(PORT2, "z"), (PORT1, "a")], None);
    install(&tx, &m, &o, initial(), JOURNAL).unwrap();
    confirmed(&tx);
    let selected = tx.inspect().unwrap();
    let reg = selected.desired.manifest().registry();
    assert_eq!(keys(reg), ["z", "a"]);
    for (token, key) in [("new-z", "!"), ("new-a", "0")] {
        fx.put(&format!("working/ports/{token}/metadata.json"),serde_json::json!({"kind":"metadata","key":key,"configuration":{"name":key,"inherit_from":"site"}}).to_string().as_bytes());
    }
    let draft = import::import_working(&tx.inventory().unwrap(), reg).unwrap();
    assert_eq!(keys(draft.registry()), ["z", "a", "0", "!"]);
}
#[test]
fn review_identical_edited_bytes_and_external_deletion_need_durable_baseline() {
    for (present, point) in [
        (true, Boundary::WorkingFileSync),
        (false, Boundary::WorkingDirSync),
    ] {
        let (fx, store) = Fixture::new();
        let g = store.try_edit().unwrap();
        let mut tx = Transaction::new(&g, LIMITS);
        let (m, o) = graph("initial", &[], Some((ResourceKind::Radio, true)));
        install(&tx, &m, &o, initial(), JOURNAL).unwrap();
        confirmed(&tx);
        let old = tx.inspect().unwrap();
        let (dest, bytes) = prepared("edited");
        fx.put("working/site/metadata.json", &bytes);
        fs::remove_file(fx.0.join("working/site/radio.json")).unwrap();
        let observed = digest(&tx.inventory().unwrap());
        install(
            &tx,
            &dest,
            &[(SITE.parse().unwrap(), bytes)],
            Admission::Reload {
                state: old.digest,
                working: observed,
            },
            NEXT,
        )
        .unwrap();
        let fault = |p| {
            if p == point {
                Err(TransactionError::DurabilityUnknown)
            } else {
                Ok(())
            }
        };
        tx.boundary = Some(&fault);
        assert_eq!(
            tx.reconcile(),
            Err(TransactionError::DurabilityUnknown),
            "present={present}"
        );
        assert!(tx.inspect().unwrap().state.journal.is_some());
        tx.boundary = None;
        tx.reconcile().unwrap();
    }
}

#[test]
fn review_late_working_edit_preserves_the_selected_journal() {
    use std::cell::Cell;

    const SITE_FILE: &str = "working/site/metadata.json";
    let (fx, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let (initial_manifest, initial_objects) = graph("initial", &[(PORT1, "retired")], None);
    install(&tx, &initial_manifest, &initial_objects, initial(), JOURNAL).unwrap();
    confirmed(&tx);
    let original_site = fs::read(fx.0.join(SITE_FILE)).unwrap();
    let retired = fx.0.join(format!("working/ports/{PORT1}"));
    assert!(retired.join("metadata.json").exists());

    let (next_manifest, next_site) = prepared("next");
    let next_objects = [(SITE.parse().unwrap(), next_site)];
    let admission = Admission::Save {
        state: tx.inspect().unwrap().digest,
    };
    install(&tx, &next_manifest, &next_objects, admission, NEXT).unwrap();
    let pending = tx.inspect().unwrap();
    assert_eq!(pending.status, StartupStatus::Interrupted);
    assert!(pending.state.journal.is_some());

    // Another local writer can obstruct directory removal after the last tracked file is gone.
    let saved_selector = fs::read(fx.0.join("state.json")).unwrap();
    let obstruct_prune = |obstruct: &dyn Fn(), expected| {
        let injected = Cell::new(false);
        let after_removal = |point| {
            if point == Boundary::Working {
                assert!(!injected.replace(true));
                assert!(!retired.join("metadata.json").exists());
                obstruct();
            }
            Ok(())
        };
        assert_eq!(
            Transaction::new(&guard, LIMITS)
                .with_checkpoint(&after_removal)
                .reconcile(),
            Err(expected)
        );
        assert!(injected.get());
        assert_eq!(fs::read(fx.0.join("state.json")).unwrap(), saved_selector);
        assert_eq!(fs::read(fx.0.join(SITE_FILE)).unwrap(), original_site);
    };
    let note = retired.join("operator-note.txt");
    obstruct_prune(
        &|| fs::write(&note, b"keep this note").unwrap(),
        TransactionError::ExternalEdit,
    );
    assert_eq!(fs::read(&note).unwrap(), b"keep this note");
    fs::remove_file(note).unwrap();

    let mode = |bits| fs::set_permissions(&retired, fs::Permissions::from_mode(bits)).unwrap();
    obstruct_prune(&|| mode(0o750), TransactionError::StorageFault);
    assert_eq!(
        fs::metadata(&retired).unwrap().permissions().mode() & 0o777,
        0o750
    );
    mode(0o700);

    let (_, external_site) = prepared("edited-later");
    let edited = Cell::new(false);
    let checkpoint = |point| {
        if point == Boundary::Working {
            assert!(
                !edited.replace(true),
                "only the port removal should publish"
            );
            assert!(!retired.join("metadata.json").exists());
            fx.put(SITE_FILE, &external_site);
        }
        Ok(())
    };
    assert_eq!(
        Transaction::new(&guard, LIMITS)
            .with_checkpoint(&checkpoint)
            .reconcile(),
        Err(TransactionError::ExternalEdit)
    );
    assert!(edited.get());
    assert!(!retired.exists());
    assert_eq!(fs::read(fx.0.join(SITE_FILE)).unwrap(), external_site);
    let retained = tx.inspect().unwrap();
    assert_eq!(retained.status, StartupStatus::ExternalEdit);
    assert_eq!(retained.digest, pending.digest);
    assert_eq!(retained.state.journal, pending.state.journal);

    fx.put(SITE_FILE, &original_site);
    confirmed(&tx);
    let recovered = tx.inspect().unwrap();
    assert_eq!(recovered.status, StartupStatus::Ready);
    assert!(recovered.state.journal.is_none());
    assert_eq!(recovered.state.desired, pending.state.desired);
    assert_eq!(fs::read(fx.0.join(SITE_FILE)).unwrap(), next_objects[0].1);
    assert!(!retired.exists());
}

#[test]
fn review_retired_port_directories_free_space_for_the_next_port() {
    let (fx, store) = Fixture::new();
    let g = store.try_edit().unwrap();
    let tx = Transaction::new(
        &g,
        CaptureLimits {
            max_paths: 5,
            ..LIMITS
        },
    );
    let (m, o) = graph("initial", &[(PORT1, "first")], None);
    install(&tx, &m, &o, initial(), JOURNAL).unwrap();
    confirmed(&tx);
    for (id, key, rev, j) in [
        (PORT2, "two", "second", NEXT),
        (PORT1, "one", "third", RESTORE),
    ] {
        let prior = tx.inspect().unwrap();
        let (m, o) = graph(rev, &[(id, key)], None);
        install(
            &tx,
            &m,
            &o,
            Admission::Save {
                state: prior.digest,
            },
            j,
        )
        .unwrap();
        confirmed(&tx);
        assert_eq!(fs::read_dir(fx.0.join("working/ports")).unwrap().count(), 1);
    }
}
#[test]
fn review_unpopulated_site_protocol_default_retains_bound_id() {
    let (fx, store) = Fixture::new();
    let g = store.try_edit().unwrap();
    let tx = Transaction::new(&g, LIMITS);
    let (m, o) = graph("initial", &[], Some((ResourceKind::Echolink, false)));
    install(&tx, &m, &o, initial(), JOURNAL).unwrap();
    confirmed(&tx);
    let selected = tx.inspect().unwrap();
    let old = selected.desired.manifest().registry();
    let draft = import::import_working(&tx.inventory().unwrap(), old).unwrap();
    assert!(draft.registry().by_id(DEFAULT.parse().unwrap()).is_some());
    fx.put(
        "working/site/protocol-defaults/echolink.json",
        serde_json::json!({"id":DEFAULT,"kind":"echolink","configuration":{}})
            .to_string()
            .as_bytes(),
    );
    assert!(
        import::import_working(&tx.inventory().unwrap(), draft.registry())
            .unwrap()
            .envelope(DEFAULT.parse().unwrap())
            .is_some()
    );
}
#[test]
fn review_unrepresentable_confirmation_rejected_before_first_selection() {
    let (_fx, store) = Fixture::new();
    let g = store.try_edit().unwrap();
    let tx = Transaction::new(&g, LIMITS);
    let (m, o) = graph("base", &[], None);
    let m = renamed(&m, "x", &"x".repeat(3500));
    assert_eq!(
        install(&tx, &m, &o, initial(), JOURNAL),
        Err(TransactionError::InvalidCandidate)
    );
    assert_eq!(g.read_state(10000).unwrap(), None);
}
#[test]
fn review_post_promotion_recovery_capacity_before_first_selection() {
    let (m, objects) = graph("base", &[], None);
    let manifest = renamed(&m, "x", &"x".repeat(3171));
    // With the explicit empty retained_recovery array, confirmation takes 10,023 bytes.
    // A later recovery_required retains the promoted LKG and takes eight more bytes.
    for limit in [10_023, 10_030, 10_031] {
        let (_fixture, store) = Fixture::new();
        let guard = store.try_edit().unwrap();
        let tx = Transaction::new(
            &guard,
            CaptureLimits {
                max_file_bytes: limit,
                ..LIMITS
            },
        );
        let result = install(&tx, &manifest, &objects, initial(), JOURNAL);
        if limit < 10_031 {
            assert_eq!(result, Err(TransactionError::InvalidCandidate));
            assert!(guard.read_state(limit).unwrap().is_none());
        } else {
            result.unwrap();
            confirmed(&tx);
            let confirmed = guard.read_state(limit).unwrap().unwrap();
            assert_eq!(confirmed.len(), 10_023);
            // A narrower reader can open the selected graph but cannot write the longer receipt.
            let narrowed = Transaction::new(
                &guard,
                CaptureLimits {
                    max_file_bytes: limit - 1,
                    ..LIMITS
                },
            );
            let prior = narrowed.inspect().unwrap();
            assert_eq!(prior.state.activation, Activation::Confirmed);
            let error = narrowed
                .record_activation(&prior, Activation::RecoveryRequired)
                .unwrap_err();
            assert_eq!(error.observed, Activation::RecoveryRequired);
            assert_eq!(error.error, TransactionError::StorageFault);
            assert_eq!(guard.read_state(limit).unwrap().unwrap(), confirmed);
            assert!(narrowed.inspect().unwrap().bookkeeping_fault);

            tx.record_activation(&tx.inspect().unwrap(), Activation::RecoveryRequired)
                .unwrap();
            assert_eq!(guard.read_state(limit).unwrap().unwrap().len(), 10_031);
            let selected = tx.inspect().unwrap();
            assert!(!selected.bookkeeping_fault);
            assert_eq!(
                selected.state.last_known_good.as_ref(),
                Some(&selected.state.desired)
            );
            assert_eq!(selected.state.activation, Activation::RecoveryRequired);
        }
    }
}

#[test]
fn review_omitted_orphan_requires_its_directory_sync_before_selection() {
    let (fx, store) = Fixture::new();
    let g = store.try_edit().unwrap();
    let mut tx = Transaction::new(&g, LIMITS);
    first(&tx);
    let old = tx.inspect().unwrap();
    let (dest, bytes) = prepared("orphan");
    fx.put(&format!("objects/{SITE}/orphan.json"), &bytes);
    let fault = |p| {
        if p == Boundary::OrphanSync {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    tx.boundary = Some(&fault);
    assert_eq!(
        install(&tx, &dest, &[], Admission::Save { state: old.digest }, NEXT),
        Err(TransactionError::StorageFault)
    );
    assert_eq!(tx.inspect().unwrap().digest, old.digest);
}

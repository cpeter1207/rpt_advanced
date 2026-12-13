//! Real store crash/retry sequence; accepted and observed runtime state remain separate.
mod maintenance;
mod private;
pub(crate) use private::maintenance::fix1_keys;
pub(super) use private::maintenance::with_private_transaction;
mod review;
use super::*;
use rpt_advanced_core::config::resources::{
    candidate::{ResourceBinding, ResourceId, ResourceKind, ResourceScope},
    manifest::{ObjectReference, PublicManifest},
};
use rptadv_peer_support::working_files::WorkingFiles;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
};

const SITE: &str = "48a69011-0563-43e2-b694-4db9b447b35e";
const STORE: &str = "31271e86-b1d8-490a-b576-008d69fa0428";
const JOURNAL: &str = "31271e86-b1d8-490a-b576-008d69fa0429";
const LIMITS: CaptureLimits = CaptureLimits {
    max_paths: 100,
    max_path_bytes: 256,
    max_file_bytes: 10000,
    max_total_bytes: 100000,
};
fn prepared(revision: &str) -> (PublicManifest, Vec<u8>) {
    let id: ResourceId = SITE.parse().unwrap();
    let binding = ResourceBinding {
        id,
        scope: ResourceScope::Site(id),
        kind: ResourceKind::Metadata,
    };
    let bytes = serde_json::json!({"id": SITE, "kind": "metadata", "configuration":{
        "name": revision, "inherit_from": null
    }})
    .to_string()
    .into_bytes();
    let reference = ObjectReference::new(revision.parse().unwrap(), hash(&bytes));
    let manifest = PublicManifest::new(
        revision.parse().unwrap(),
        revision.parse().unwrap(),
        id,
        &[],
        [(binding, Some(reference))],
    )
    .unwrap();
    (manifest, bytes)
}
#[test]
fn interrupted_publication_preserves_third_bytes_until_explicit_recovery() {
    let path = std::env::temp_dir().join(format!("rptadv-storage-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    struct Cleanup<'a>(&'a std::path::Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            fs::remove_dir_all(self.0).unwrap();
        }
    }
    let _cleanup = Cleanup(&path);
    let store = WorkingFiles::provision(&path, STORE.parse().unwrap()).unwrap();
    let guard = store.try_edit().unwrap();
    let transaction = Transaction::new(&guard, LIMITS);
    let empty = transaction.inventory().unwrap();
    let (manifest, bytes) = prepared("r1");
    let store_id = STORE.parse().unwrap();
    let journal_id = JOURNAL.parse().unwrap();
    transaction
        .commit(
            Admission::Provision { store: store_id },
            &empty,
            &manifest,
            &[(SITE.parse().unwrap(), &bytes)],
            journal_id,
        )
        .unwrap();
    assert_eq!(
        transaction.inspect().unwrap().status,
        StartupStatus::Interrupted
    );
    let working = path.join("working/site/metadata.json");
    fs::create_dir_all(working.parent().unwrap()).unwrap();
    fs::set_permissions(working.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&working, b"external editor").unwrap();
    fs::set_permissions(&working, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(transaction.reconcile(), Err(TransactionError::ExternalEdit));
    assert_eq!(fs::read(&working).unwrap(), b"external editor");
    fs::remove_file(&working).unwrap();
    transaction.reconcile().unwrap();
    assert_eq!(fs::read(&working).unwrap(), bytes);
    let loaded = transaction.inspect().unwrap();
    assert_eq!(loaded.status, StartupStatus::Interrupted);
    assert!(loaded.state.last_known_good.is_none());
    assert_eq!(loaded.state.activation, Activation::Pending);
    let pending = transaction
        .record_activation(&loaded, loaded.state.activation)
        .unwrap_err();
    assert_eq!(pending.observed, Activation::Pending);
    assert_eq!(pending.error, TransactionError::Conflict);
    let unchanged = transaction.inspect().unwrap();
    assert_eq!(unchanged.digest, loaded.digest);
    assert!(!unchanged.bookkeeping_fault);

    let mut mismatched = transaction.inspect().unwrap();
    mismatched.state.desired.revision = "r2".parse().unwrap();
    let rejected = transaction
        .record_activation(&mismatched, Activation::Confirmed)
        .unwrap_err();
    assert_eq!(rejected.observed, Activation::Confirmed);
    assert_eq!(rejected.error, TransactionError::Conflict);
    let unchanged = transaction.inspect().unwrap();
    assert_eq!(unchanged.digest, loaded.digest);
    assert_eq!(unchanged.state.desired, loaded.state.desired);
    assert_eq!(unchanged.state.activation, Activation::Pending);

    transaction
        .record_activation(&loaded, Activation::Confirmed)
        .unwrap();
    let confirmed = transaction.inspect().unwrap();
    assert_eq!(confirmed.status, StartupStatus::Ready);
    assert_eq!(confirmed.state.desired, loaded.state.desired);
    assert_eq!(
        confirmed.state.last_known_good.as_ref(),
        Some(&loaded.state.desired)
    );
    fs::write(&working, b"").unwrap();
    assert_eq!(
        transaction.inspect().unwrap().status,
        StartupStatus::ExternalEdit
    );
}

struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new() -> (Self, WorkingFiles) {
        let path = std::env::temp_dir().join(format!(
            "rptadv-transaction-{}",
            rptadv_peer_support::working_files::transaction::new_identity().unwrap()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let store = WorkingFiles::provision(&path, STORE.parse().unwrap()).unwrap();
        (Self(path), store)
    }
    fn managed_store(
        &self,
    ) -> Result<
        std::sync::Arc<crate::management::ManagedStore>,
        rpt_advanced_core::runtime::RuntimeError,
    > {
        crate::management::ManagedStore::open(&self.0, STORE.parse().unwrap(), LIMITS)
            .map(std::sync::Arc::new)
    }

    fn put(&self, relative: &str, bytes: &[u8]) {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let path = self.0.join(relative);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path.parent().unwrap())
            .unwrap();
        fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn first(tx: &Transaction<'_, '_>) {
    let (manifest, bytes) = prepared("first");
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
    tx.reconcile().unwrap();
    tx.record_activation(&tx.inspect().unwrap(), Activation::Confirmed)
        .unwrap();
}

pub(crate) fn with_confirmed_management_store(
    test: impl FnOnce(std::sync::Arc<crate::management::ManagedStore>),
) {
    let (fixture, files) = Fixture::new();
    {
        let guard = files.try_edit().unwrap();
        first(&Transaction::new(&guard, LIMITS));
    }
    drop(files);
    test(fixture.managed_store().unwrap());
}

pub(super) fn with_public_gc_plan(
    test: impl FnOnce(
        &EditGuard<'_>,
        &rptadv_peer_support::working_files::WriterLease,
        ResourceId,
        CaptureLimits,
    ),
) {
    let (_fixture, files) = Fixture::new();
    let guard = files.try_edit().unwrap();
    first(&Transaction::new(&guard, LIMITS));
    maintenance::fix1_orphan(&guard, "public-gc-orphan");
    test(
        &guard,
        files.provisioning_writer_lease().unwrap(),
        STORE.parse().unwrap(),
        LIMITS,
    );
}

pub(super) fn with_public_transaction(
    test: impl FnOnce(&EditGuard<'_>, ResourceId, CaptureLimits),
) {
    let (_fixture, files) = Fixture::new();
    let guard = files.try_edit().unwrap();
    first(&Transaction::new(&guard, LIMITS));
    test(&guard, STORE.parse().unwrap(), LIMITS);
}

#[test]
fn private_edit_batch_rejects_unregistered_or_duplicate_credential_removals() {
    use crate::configuration_private::{CredentialEdit, Credentials, PrivateStore};
    use rpt_advanced_core::{
        config::resources::profiles::credentials::{CredentialOwner, CredentialSlot},
        management::patch::PrivateChange,
    };

    with_public_transaction(|guard, store, limits| {
        let station = "42000000-0000-4000-8000-000000000102".parse().unwrap();
        let id = "42000000-0000-4000-8000-000000000103".parse().unwrap();
        let slot = CredentialSlot::Phone;
        let owner = CredentialOwner {
            binding: ResourceBinding {
                id,
                scope: ResourceScope::Port(station),
                kind: ResourceKind::PhonePatch,
            },
            parent: None,
            affinity: None,
        };
        let owners = std::collections::BTreeMap::from([((id, slot), owner)]);
        let settings = PrivateStore {
            guard,
            store,
            limits,
            write_key: None,
        };
        let selected = guard.read_state(limits.max_file_bytes).unwrap().unwrap();
        let remove = |resource| CredentialEdit {
            resource,
            slot,
            change: PrivateChange::Remove,
        };
        for edits in [vec![remove(station)], vec![remove(id), remove(id)]] {
            assert_eq!(
                settings.prepare(&Credentials::default(), &owners, &edits),
                Err(TransactionError::InvalidCandidate),
            );
        }
        assert_eq!(
            settings.prepare(&Credentials::default(), &owners, &[]),
            Ok((None, 0)),
        );
        assert_eq!(
            guard.read_state(limits.max_file_bytes).unwrap(),
            Some(selected),
        );
    });
}

#[test]
fn port_graph_preserves_named_overrides_when_a_create_has_the_wrong_scope_or_key() {
    use crate::management::{Fault, graph::Graph};
    use rpt_advanced_core::config::resources::PortKey;
    use serde_json::{Value, json};

    let (_fixture, working) = Fixture::new();
    let guard = working.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let selected = tx.inspect().unwrap();
    let site = ResourceScope::Site(selected.desired.manifest().registry().site_id());
    let mut graph = Graph::selected(&selected.desired);
    let mut create = |scope, kind, key: &str, fields: Value| {
        let member = graph.create(scope, kind, Some(PortKey::new(key))).unwrap();
        graph
            .replace(member, fields.as_object().unwrap().clone())
            .unwrap();
        member
    };
    let port = create(
        site,
        ResourceKind::Metadata,
        "north",
        json!({"name":"North","inherit_from":"site"}),
    );
    let kind = ResourceKind::Announcement;
    let site_notice = create(site, kind, "notice", json!({"content":"Site notice"}));
    let local_notice = create(
        port.scope,
        kind,
        "notice",
        json!({"content":"North notice"}),
    );
    let mailbox = ResourceKind::Mailbox;
    let site_box = create(site, mailbox, "8001", json!({"callsign":"N0A"}));
    let port_box = create(port.scope, mailbox, "8002", json!({"callsign":"N0B"}));
    let occupied = PortKey::new("8003");
    create(site, mailbox, occupied.as_str(), json!({"callsign":"N0C"}));
    assert_ne!(site_notice.id, local_notice.id);
    let before = graph.manifest(port.id).unwrap();
    let key = PortKey::new("notice");
    for rejected in [ResourceKind::Sensor, ResourceKind::Allstarlink] {
        assert_eq!(
            graph.create(port.scope, rejected, Some(key.clone())),
            Err(Fault::Conflict)
        );
    }
    let after = graph.manifest(port.id).unwrap();
    assert!(after.same_configuration(&before));
    for member in [site_notice, local_notice] {
        assert_eq!(
            after.registry().named_binding(member.scope, kind, &key),
            Some(member)
        );
    }
    assert!(
        after
            .registry()
            .binding(port.scope, ResourceKind::Allstarlink)
            .is_none()
    );
    assert_eq!(
        graph.rename_member(site_box, occupied),
        Err(Fault::Conflict)
    );
    assert!(graph.manifest(port.id).unwrap().same_configuration(&before));

    let port_number = PortKey::new("8002");
    graph.rename_member(site_box, port_number.clone()).unwrap();
    graph
        .replace(
            site_box,
            serde_json::from_value(json!({"callsign":"N0A"})).unwrap(),
        )
        .unwrap();

    let renamed = graph.manifest(port.id).unwrap();
    for binding in [site_box, port_box] {
        assert_eq!(
            renamed
                .registry()
                .named_binding(binding.scope, mailbox, &port_number),
            Some(binding)
        );
    }
    assert_ne!(
        renamed.reference(site_box.id),
        before.reference(site_box.id)
    );
    assert_eq!(
        renamed.reference(port_box.id),
        before.reference(port_box.id)
    );
    graph.assemble(&renamed).unwrap();
}

#[test]
fn manual_link_save_preserves_the_record_when_the_selection_exceeds_the_storage_limit() {
    use crate::management::{Fault, ManagedStore, manual_links::ManualLinks};
    use rpt_advanced_core::link::Mode;

    let (fixture, working) = Fixture::new();
    first(&Transaction::new(&working.try_edit().unwrap(), LIMITS));
    drop(working);
    let limits = CaptureLimits {
        max_file_bytes: 1024,
        ..LIMITS
    };
    let open = || ManagedStore::open(&fixture.0, STORE.parse().unwrap(), limits).unwrap();
    let store = open();
    let owner = crate::fixture::station::LOCAL.parse().unwrap();
    let manual = |peer: &str, mode| ManualLinks::from([(owner, [(peer.to_owned(), mode)].into())]);
    let saved = manual("2000", Mode::TRANSCEIVE);
    assert!(store.read_manual_links().unwrap().is_empty());
    store.save_manual_links(&saved).unwrap();
    let path = fixture.0.join("permanent-links.json");
    let saved_bytes = fs::read(&path).unwrap();

    let oversized = ManualLinks::from([(
        owner,
        (4000..4064)
            .map(|remote| (remote.to_string(), Mode::LOCAL_MONITOR))
            .collect(),
    )]);
    assert_eq!(store.save_manual_links(&oversized), Err(Fault::Storage));
    assert_eq!(fs::read(&path).unwrap(), saved_bytes);
    drop(store);

    let store = open();
    assert_eq!(store.read_manual_links().unwrap(), saved);
    let replacement = manual("3009999", Mode::MONITOR);
    store.save_manual_links(&replacement).unwrap();
    assert_eq!(store.read_manual_links().unwrap(), replacement);
    store.save_manual_links(&ManualLinks::new()).unwrap();
    assert!(store.read_manual_links().unwrap().is_empty());
}

#[test]
fn commit_rejects_duplicate_and_mismatched_objects_before_publication() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let old = tx.inspect().unwrap();
    let working = tx.inventory().unwrap();
    let working_path = fixture.0.join("working/site/metadata.json");
    let old_bytes = fs::read(&working_path).unwrap();
    let (manifest, bytes) = prepared("verified");
    let (_, mismatched) = prepared("different");
    let site = SITE.parse().unwrap();
    let journal: ResourceId = "51000000-0000-4000-8000-000000000001".parse().unwrap();
    let duplicate = [(site, bytes.as_slice()), (site, bytes.as_slice())];
    let wrong_hash = [(site, mismatched.as_slice())];
    let oversized = vec![(site, bytes.as_slice()); LIMITS.max_paths + 1];
    let submit = |objects: &[(ResourceId, &[u8])]| {
        tx.commit(
            Admission::Save { state: old.digest },
            &working,
            &manifest,
            objects,
            journal,
        )
    };
    let unpublished = [
        fixture.0.join(format!("objects/{SITE}/verified.json")),
        fixture.0.join("manifests/verified.json"),
        fixture.0.join(format!("journals/{journal}.json")),
    ];

    for objects in [duplicate.as_slice(), wrong_hash.as_slice(), &oversized] {
        assert_eq!(submit(objects), Err(TransactionError::InvalidCandidate));
        let selected = tx.inspect().unwrap();
        assert_eq!(selected.digest, old.digest);
        assert_eq!(selected.status, StartupStatus::Ready);
        assert_eq!(fs::read(&working_path).unwrap(), old_bytes);
        assert!(unpublished.iter().all(|path| !path.try_exists().unwrap()));
    }

    assert_eq!(old.require_available_storage(), Ok(()));
    guard.set_bookkeeping_fault(true);
    assert_eq!(
        tx.inspect().unwrap().require_available_storage(),
        Err(TransactionError::StorageFault)
    );
    guard.set_bookkeeping_fault(false);

    let tree = fixture.0.join("working");
    let held = fixture.0.join("held-working");
    fs::rename(&tree, &held).unwrap();
    let interrupted = tx.inspect().unwrap();
    assert_eq!(interrupted.status, StartupStatus::StorageFault);
    assert_eq!(
        interrupted.require_available_storage(),
        Err(TransactionError::StorageFault)
    );
    assert_eq!(interrupted.digest, old.digest);
    assert_eq!(
        submit(&[(site, bytes.as_slice())]),
        Err(TransactionError::StorageFault)
    );
    assert!(unpublished.iter().all(|path| !path.try_exists().unwrap()));
    assert_eq!(
        fs::read(held.join("site/metadata.json")).unwrap(),
        old_bytes
    );
    fs::rename(held, tree).unwrap();
    submit(&[(site, bytes.as_slice())]).unwrap();
    tx.reconcile().unwrap();
    assert_eq!(fs::read(&working_path).unwrap(), bytes);
}

#[test]
fn publication_rechecks_late_working_additions_before_committing_and_activating() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let previous = tx.inspect().unwrap();
    let source = tx.inventory().unwrap();
    let (manifest, bytes) = prepared("next");
    let journal_id = "51000000-0000-4000-8000-000000000002".parse().unwrap();
    let submit = |tx: &Transaction<'_, '_>| {
        tx.commit(
            Admission::Save {
                state: previous.digest,
            },
            &source,
            &manifest,
            &[(SITE.parse().unwrap(), bytes.as_slice())],
            journal_id,
        )
    };
    let ports = fixture.0.join("working/ports");
    let create_ports = || fs::DirBuilder::new().mode(0o700).create(&ports).unwrap();
    let late_directory = |point| {
        if point == Boundary::Journal {
            create_ports();
        }
        Ok(())
    };
    assert_eq!(
        submit(&Transaction::new(&guard, LIMITS).with_checkpoint(&late_directory)),
        Err(TransactionError::ExternalEdit)
    );
    assert!(ports.is_dir());
    assert_eq!(tx.inspect().unwrap().digest, previous.digest);
    fs::remove_dir(&ports).unwrap();

    submit(&tx).unwrap();
    let pending = tx.inspect().unwrap();
    assert!(pending.state.journal.is_some());
    assert_eq!(submit(&tx), Err(TransactionError::Conflict));
    let err = tx
        .record_activation(&pending, Activation::Confirmed)
        .unwrap_err();
    assert_eq!(err.error, TransactionError::Conflict);
    assert_eq!(err.observed, Activation::Confirmed);
    assert_eq!(tx.inspect().unwrap().digest, pending.digest);

    // Add a new catalog entry while syncing the captured files. The inodes
    // already being synced are unchanged, so only a full inventory finds it.
    let extra_profile = "working/site/radio.json";
    let profile = br#"{"kind":"radio","configuration":{}}"#;
    for add_directory in [false, true] {
        let late_entry = |point| {
            if point == Boundary::WorkingFileSync {
                if add_directory {
                    create_ports();
                } else {
                    fixture.put(extra_profile, profile);
                }
            }
            Ok(())
        };
        assert_eq!(
            Transaction::new(&guard, LIMITS)
                .with_checkpoint(&late_entry)
                .reconcile(),
            Err(TransactionError::ExternalEdit)
        );
        assert_eq!(tx.inspect().unwrap().digest, pending.digest);
        if add_directory {
            assert!(ports.is_dir());
            fs::remove_dir(&ports).unwrap();
        } else {
            let path = fixture.0.join(extra_profile);
            assert_eq!(fs::read(&path).unwrap(), profile);
            fs::remove_file(path).unwrap();
        }
    }

    tx.reconcile().unwrap();
    tx.record_activation(&tx.inspect().unwrap(), Activation::Confirmed)
        .unwrap();
    let active = tx.inspect().unwrap();
    assert_eq!(active.status, StartupStatus::Ready);
    assert!(!active.bookkeeping_fault);
    assert_eq!(active.state.desired, pending.state.desired);
    assert_eq!(
        fs::read(fixture.0.join("working/site/metadata.json")).unwrap(),
        bytes
    );
}

#[test]
fn restart_after_each_durable_boundary_selects_only_the_committed_graph() {
    for boundary in [
        Boundary::Objects,
        Boundary::Manifest,
        Boundary::Journal,
        Boundary::Pointer,
        Boundary::Working,
        Boundary::Clean,
    ] {
        let (fixture, store) = Fixture::new();
        {
            let guard = store.try_edit().unwrap();
            let mut tx = Transaction::new(&guard, LIMITS);
            first(&tx);
            let selected = tx.inspect().unwrap();
            let fault = |point| {
                if point == boundary {
                    Err(TransactionError::StorageFault)
                } else {
                    Ok(())
                }
            };
            tx.boundary = Some(&fault);
            let (manifest, bytes) = prepared("second");
            let result = tx
                .commit(
                    Admission::Save {
                        state: selected.digest,
                    },
                    &tx.inventory().unwrap(),
                    &manifest,
                    &[(SITE.parse().unwrap(), &bytes)],
                    "3f08c9e7-d5a6-4881-b210-ef9a96d59db2".parse().unwrap(),
                )
                .and_then(|_| tx.reconcile());
            assert_eq!(result, Err(TransactionError::StorageFault), "{boundary:?}");
        }
        let reopened = WorkingFiles::open(&fixture.0).unwrap();
        let guard = reopened.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        let selected = tx.inspect().unwrap();
        let committed = matches!(
            boundary,
            Boundary::Pointer | Boundary::Working | Boundary::Clean
        );
        assert_eq!(
            selected.state.desired.revision.as_str(),
            if committed { "second" } else { "first" }
        );
        assert_eq!(
            selected.state.last_known_good.unwrap().revision.as_str(),
            "first"
        );
        assert_eq!(
            selected.status,
            if committed {
                StartupStatus::Interrupted
            } else {
                StartupStatus::Ready
            }
        );
        tx.reconcile().unwrap();
        assert_eq!(
            fs::read(fixture.0.join("working/site/metadata.json")).unwrap(),
            prepared(if committed { "second" } else { "first" }).1
        );
    }
}

#[test]
fn preserving_dirty_or_corrupt_working_and_selecting_inputs() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let mut tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let old = tx.inspect().unwrap();
    let before = tx.inventory().unwrap();
    let (manifest, bytes) = prepared("second");
    let objects = [(SITE.parse().unwrap(), bytes.as_slice())];
    let journal = "3f08c9e7-d5a6-4881-b210-ef9a96d59db2".parse().unwrap();
    let during_stage = |point| {
        if point == Boundary::Journal {
            fixture.put("working/site/radio.json", b"");
        }
        Ok(())
    };
    tx.boundary = Some(&during_stage);
    assert_eq!(
        tx.commit(
            Admission::Save { state: old.digest },
            &before,
            &manifest,
            &objects,
            journal
        ),
        Err(TransactionError::ExternalEdit)
    );
    tx.boundary = None;
    assert_eq!(tx.inspect().unwrap().digest, old.digest);
    assert_eq!(
        tx.commit(
            Admission::Save { state: old.digest },
            &tx.inventory().unwrap(),
            &manifest,
            &objects,
            journal
        ),
        Err(TransactionError::ExternalEdit)
    );
    assert_eq!(
        tx.commit(
            Admission::Reload {
                state: old.digest,
                working: digest(&before)
            },
            &tx.inventory().unwrap(),
            &manifest,
            &objects,
            journal
        ),
        Err(TransactionError::ExternalEdit)
    );
    fs::remove_file(fixture.0.join("working/site/radio.json")).unwrap();
    tx.commit(
        Admission::Save { state: old.digest },
        &before,
        &manifest,
        &objects,
        journal,
    )
    .unwrap();
    let state_path = fixture.0.join("state.json");
    let journal_path = fixture.0.join(format!("journals/{journal}.json"));
    let original = fs::read(&state_path).unwrap();
    let original_journal = fs::read(&journal_path).unwrap();
    fs::write(&journal_path, b"{}").unwrap();
    assert!(matches!(tx.inspect(), Err(TransactionError::StorageFault)));
    let mut wrong: serde_json::Value = serde_json::from_slice(&original_journal).unwrap();
    wrong["store_uuid"] = serde_json::json!(SITE);
    let altered = wrong.to_string();
    fs::write(&journal_path, &altered).unwrap();
    let mut selector = StatePointer::decode(&original).unwrap().value;
    selector.journal.as_mut().unwrap().sha256 = hash(altered.as_bytes());
    fs::write(&state_path, selector.encode().unwrap()).unwrap();
    assert!(matches!(tx.inspect(), Err(TransactionError::StorageFault)));
    fs::write(&journal_path, &original_journal).unwrap();
    for corrupt in [
        b"".as_slice(),
        br#"{"format_version":8}"#,
        br#"{"format_version":1,"format_version":1}"#,
    ] {
        fs::write(&state_path, corrupt).unwrap();
        assert!(matches!(tx.inspect(), Err(TransactionError::StorageFault)));
        assert_eq!(fs::read(&state_path).unwrap(), corrupt);
    }
    fs::write(&state_path, &original).unwrap();
    fs::remove_file(fixture.0.join("working/site/metadata.json")).unwrap();
    assert_eq!(tx.reconcile(), Err(TransactionError::ExternalEdit));
    let err = tx
        .record_activation(&old, Activation::Confirmed)
        .unwrap_err();
    assert_eq!(err.observed, Activation::Confirmed);
    assert_eq!(err.error, TransactionError::Conflict);
    assert!(guard.bookkeeping_fault());
    assert_eq!(
        Transaction::new(&guard, LIMITS).commit(
            Admission::Save { state: old.digest },
            &before,
            &manifest,
            &objects,
            journal
        ),
        Err(TransactionError::StorageFault)
    );
}

#[test]
fn readback_refuses_publication_records_for_a_different_selection() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let old = tx.inspect().unwrap();
    let source = tx.inventory().unwrap();
    let (manifest, bytes) = prepared("second");
    let journal = "3f08c9e7-d5a6-4881-b210-ef9a96d59db2".parse().unwrap();
    tx.commit(
        Admission::Save { state: old.digest },
        &source,
        &manifest,
        &[(SITE.parse().unwrap(), bytes.as_slice())],
        journal,
    )
    .unwrap();

    let selected = tx.inspect().unwrap();
    assert_eq!(selected.status, StartupStatus::Interrupted);
    let journal_path = fixture.0.join(format!("journals/{journal}.json"));
    let state_path = fixture.0.join("state.json");
    let working_path = fixture.0.join("working/site/metadata.json");
    let original_journal = fs::read(&journal_path).unwrap();
    let original_state = fs::read(&state_path).unwrap();
    let previous_working = fs::read(&working_path).unwrap();

    let check_journal = |part: &str, alter: &dyn Fn(&mut PublicationJournal)| {
        let mut journal =
            PublicationJournal::decode(&original_journal, LIMITS.max_paths, LIMITS.max_path_bytes)
                .unwrap()
                .value;
        alter(&mut journal);
        let journal_bytes = journal
            .encode(LIMITS.max_paths, LIMITS.max_path_bytes)
            .unwrap();
        let mut state = selected.state.clone();
        state.journal.as_mut().unwrap().sha256 = hash(&journal_bytes);
        let state_bytes = state.encode().unwrap();
        fs::write(&journal_path, &journal_bytes).unwrap();
        fs::write(&state_path, &state_bytes).unwrap();
        assert!(
            matches!(tx.inspect(), Err(TransactionError::StorageFault)),
            "{part}"
        );
        assert_eq!(
            tx.reconcile(),
            Err(TransactionError::StorageFault),
            "{part}"
        );
        assert_eq!(fs::read(&working_path).unwrap(), previous_working, "{part}");
        assert_eq!(fs::read(&state_path).unwrap(), state_bytes, "{part}");
        assert_eq!(fs::read(&journal_path).unwrap(), journal_bytes, "{part}");
    };
    check_journal("identity", &|journal| journal.id = JOURNAL.parse().unwrap());
    check_journal("prior selection", &|journal| journal.prior = None);
    check_journal("desired manifest", &|journal| {
        journal.desired = old.state.desired.clone();
    });
    check_journal("target inventory", &|journal| {
        journal.target_working = digest(&source);
    });
    check_journal("target object", &|journal| {
        let change = journal
            .changes
            .iter_mut()
            .find(|change| change.path == "site/metadata.json")
            .unwrap();
        change.target.as_mut().unwrap().reference =
            ObjectReference::new("first".parse().unwrap(), hash(&bytes));
    });

    fs::write(&journal_path, original_journal).unwrap();
    fs::write(&state_path, original_state).unwrap();
    tx.reconcile().unwrap();
    assert_eq!(fs::read(&working_path).unwrap(), bytes);
    let published = tx.inspect().unwrap();
    assert_eq!(published.state.desired, selected.state.desired);
    assert_eq!(
        published.state.last_known_good.as_ref(),
        Some(&old.state.desired)
    );
    assert!(published.journal.is_none());
    tx.record_activation(&published, Activation::Confirmed)
        .unwrap();
    assert_eq!(tx.inspect().unwrap().status, StartupStatus::Ready);
}

#[test]
fn public_import_rejects_an_allocated_id_already_in_the_inventory() {
    let (fixture, files) = Fixture::new();
    let guard = files.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let accepted = tx.inspect().unwrap();
    let registry = accepted.desired.manifest().registry();
    let working = "working/site/command/macros/new-collision.json";
    let published = br#"{"kind":"macro","key":"collision","configuration":{"actions":[]}}"#;
    fixture.put(working, published);
    let inventory = tx.inventory().unwrap();

    assert_eq!(
        import::import_working_with(&inventory, registry, || Ok(registry.site_id())).err(),
        Some(TransactionError::InvalidCandidate)
    );
    assert_eq!(tx.inspect().unwrap().digest, accepted.digest);
    assert_eq!(fs::read(fixture.0.join(working)).unwrap(), published);

    let retry = import::import_working(&inventory, registry).unwrap();
    let member = retry.registry().members().first().unwrap().0;
    assert_ne!(member.id, registry.site_id());
    assert!(retry.envelope(member.id).is_some());
    assert!(retry.assemble().is_ok());
}

#[test]
fn import_new_tokens_canonicalizes_exact_keys_and_rejects_unassigned_ids() {
    use import::import_working;
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let accepted = tx.inspect().unwrap();
    let registry = accepted.desired.manifest().registry();

    let site = CapturePath::new("site/metadata.json", FileRequirement::Required).unwrap();
    let partial = guard.capture(&[site], LIMITS).unwrap();
    assert_eq!(
        import_working(&partial, registry).err(),
        Some(TransactionError::InvalidCandidate)
    );

    let note = "operator-note.txt";
    fixture.put(&format!("working/{note}"), b"maintenance window");
    let offline = guard
        .inventory(LIMITS, |path| {
            let name = path.to_str()?;
            if name == note {
                return Some(CatalogEntry::File);
            }
            match catalog::classify(name)? {
                CatalogPath::Directory => Some(CatalogEntry::Directory),
                CatalogPath::File(_) => Some(CatalogEntry::File),
            }
        })
        .unwrap();
    assert_eq!(
        import_working(&offline, registry).err(),
        Some(TransactionError::InvalidCandidate)
    );
    let note_path = fixture.0.join("working").join(note);
    assert_eq!(fs::read(&note_path).unwrap(), b"maintenance window");
    assert_eq!(
        fs::read(fixture.0.join("working/site/metadata.json")).unwrap(),
        prepared("first").1
    );
    fs::remove_file(note_path).unwrap();
    fixture.put(
        "working/site/command/macros/new-a.json",
        br#"{"kind":"macro","key":"../a/KEY","configuration":{"actions":[]}}"#,
    );
    fixture.put(
        "working/site/command/macros/new-b.json",
        br#"{"kind":"macro","key":"B","configuration":{"actions":[]}}"#,
    );
    fixture.put("working/ports/new-test/metadata.json",br#"{"kind":"metadata","key":"../Port/1","configuration":{"name":"Port","inherit_from":"site"}}"#);
    let echo = "working/ports/new-test/protocols/echolink.json";
    fixture.put(
        "working/ports/new-test/radio.json",
        br#"{"kind":"radio","configuration":{}}"#,
    );
    let invalid = br#"{"kind":"echolink","configuration":{"proxy":null}}"#;
    fixture.put(echo, invalid);
    let draft = import_working(&tx.inventory().unwrap(), registry).unwrap();
    assert!(matches!(
        crate::management::graph::Graph::import(&draft, &accepted.desired),
        Err(crate::management::Fault::Invalid)
    ));
    assert_eq!(tx.inspect().unwrap().digest, accepted.digest);
    assert_eq!(fs::read(fixture.0.join(echo)).unwrap(), invalid);

    fixture.put(echo, br#"{"kind":"echolink","configuration":{}}"#);
    let snapshot = tx.inventory().unwrap();
    let draft = import_working(&snapshot, registry).unwrap();
    crate::management::graph::Graph::import(&draft, &accepted.desired).unwrap();
    let reg = draft.registry();
    assert_eq!(
        reg.members()
            .iter()
            .map(|(_, k)| k.as_str())
            .collect::<Vec<_>>(),
        ["../a/KEY", "B"]
    );
    let version: rpt_advanced_core::config::resources::manifest::ObjectVersion =
        "second".parse().unwrap();
    let rows = reg.bindings().map(|binding| {
        let reference = draft
            .envelope(binding.id)
            .map(|b| ObjectReference::new(version.clone(), hash(b)));
        (binding, reference)
    });
    let keys = reg
        .port_keys()
        .map(|(k, id)| (id, k.clone()))
        .collect::<Vec<_>>();
    let members = reg
        .members()
        .iter()
        .map(|(b, k)| (b.id, k.clone()))
        .collect::<Vec<_>>();
    let manifest = PublicManifest::with_members(
        "second".parse().unwrap(),
        "second".parse().unwrap(),
        reg.site_id(),
        &keys,
        rows,
        &members,
    )
    .unwrap();
    let objects = reg
        .bindings()
        .filter_map(|b| Some((b.id, draft.envelope(b.id)?)))
        .collect::<Vec<_>>();
    tx.commit(
        Admission::Reload {
            state: accepted.digest,
            working: digest(&snapshot),
        },
        &snapshot,
        &manifest,
        &objects,
        "3f08c9e7-d5a6-4881-b210-ef9a96d59db2".parse().unwrap(),
    )
    .unwrap();
    tx.reconcile().unwrap();
    assert!(
        !fixture
            .0
            .join("working/site/command/macros/new-a.json")
            .exists()
    );
    assert!(!fixture.0.join("working/ports/new-test").exists());
    let saved = tx.inspect().unwrap();
    assert_eq!(
        saved.state.last_known_good.unwrap().revision.as_str(),
        "first"
    );
    let reg = saved.desired.manifest().registry();
    let first_id = reg.members()[0].0.id;
    fixture.put(
        "working/site/command/macros/new-c.json",
        br#"{"kind":"macro","key":"C","configuration":{}}"#,
    );
    let removed = reg.members()[1].0;
    fs::remove_file(
        fixture
            .0
            .join("working")
            .join(catalog::relative_path(removed)),
    )
    .unwrap();
    let port = reg.port_keys().next().unwrap().1;
    let scope = ResourceScope::Port(port);
    let ordinary = reg.binding(scope, ResourceKind::Radio).unwrap();
    let protocol = reg.binding(scope, ResourceKind::Echolink).unwrap();
    for b in [ordinary, protocol] {
        fs::remove_file(fixture.0.join("working").join(catalog::relative_path(b))).unwrap();
    }
    let draft = import_working(&tx.inventory().unwrap(), reg).unwrap();
    assert_eq!(draft.registry().by_id(ordinary.id), Some(ordinary));
    assert!(draft.envelope(ordinary.id).is_none());
    assert!(draft.registry().by_id(protocol.id).is_none());
    assert_eq!(draft.registry().members()[0].0.id, first_id);
    assert_eq!(draft.registry().members()[1].1.as_str(), "C");
    let proxy = format!(
        "working/ports/{}/protocols/echolink-proxy.json",
        reg.port_keys().next().unwrap().1
    );
    fixture.put(&proxy, br#"{"kind":"echolink-proxy","configuration":{}}"#);
    assert!(import_working(&tx.inventory().unwrap(), reg).is_err());
    fs::remove_file(fixture.0.join(proxy)).unwrap();
    let first_path = fixture
        .0
        .join("working")
        .join(catalog::relative_path(reg.members()[0].0));
    let before = fs::read(&first_path).unwrap();
    let mut altered: serde_json::Value = serde_json::from_slice(&before).unwrap();
    altered["id"] = serde_json::json!(SITE);
    fs::write(&first_path, altered.to_string()).unwrap();
    assert!(import_working(&tx.inventory().unwrap(), reg).is_err());
    fs::write(&first_path, &before).unwrap();
    for wrong_path in [
        format!("working/ports/{port}/command/macros/{first_id}.json"),
        format!("working/site/telemetry/messages/{first_id}.json"),
        "working/site/command/macros/new-existing-id.json".to_owned(),
    ] {
        fixture.put(&wrong_path, &before);
        assert_eq!(
            import_working(&tx.inventory().unwrap(), reg).err(),
            Some(TransactionError::InvalidCandidate),
            "{wrong_path}"
        );
        fs::remove_file(fixture.0.join(wrong_path)).unwrap();
    }

    let port_metadata = reg.binding(scope, ResourceKind::Metadata).unwrap();
    let radio_path = format!("working/{}", catalog::relative_path(ordinary));
    fixture.put(&radio_path, br#"{"kind":"radio","configuration":{}}"#);
    fs::remove_file(
        fixture
            .0
            .join("working")
            .join(catalog::relative_path(port_metadata)),
    )
    .unwrap();
    assert_eq!(
        import_working(&tx.inventory().unwrap(), reg).err(),
        Some(TransactionError::InvalidCandidate)
    );
    fs::remove_file(fixture.0.join(radio_path)).unwrap();
    let retired = import_working(&tx.inventory().unwrap(), reg).unwrap();
    assert_eq!(retired.registry().port_keys().count(), 0);
    assert!(retired.registry().by_id(ordinary.id).is_none());
    assert!(retired.envelope(first_id).is_some());

    fixture.put(
        "working/site/command/macros/88fd4be5-3118-4465-9098-a11df9860c79.json",
        b"{}",
    );
    assert!(import_working(&tx.inventory().unwrap(), reg).is_err());
}

#[test]
fn selecting_fields_limits_and_unsafe_working_layout_fail_closed() {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let tiny = Transaction::new(
        &guard,
        CaptureLimits {
            max_paths: 2,
            ..LIMITS
        },
    );
    let (manifest, bytes) = prepared("first");
    // The manifest and one metadata row fit. An existing empty unrelated
    // branch plus the target site/ and metadata leaf exceed the inventory cap.
    fs::DirBuilder::new()
        .mode(0o700)
        .create(fixture.0.join("working/ports"))
        .unwrap();
    assert_eq!(
        tiny.commit(
            Admission::Provision {
                store: STORE.parse().unwrap()
            },
            &tiny.inventory().unwrap(),
            &manifest,
            &[(SITE.parse().unwrap(), &bytes)],
            JOURNAL.parse().unwrap()
        ),
        Err(TransactionError::InvalidCandidate)
    );
    assert!(guard.read_state(1024).unwrap().is_none());
    first(&tx);
    let state = tx.inspect().unwrap().state;
    let mut wire: serde_json::Value = serde_json::from_slice(&state.encode().unwrap()).unwrap();
    wire["extra"] = serde_json::json!(0);
    wire["desired"]["extra"] = serde_json::json!(true);
    assert_eq!(
        StatePointer::decode(wire.to_string().as_bytes())
            .unwrap()
            .warnings
            .len(),
        2
    );
    for (pointer, bad) in [
        ("/activation/state", serde_json::json!("other")),
        ("/activation/target_revision", serde_json::json!("wrong")),
        ("/desired/sha256", serde_json::json!("1234")),
        ("/last_known_good", serde_json::Value::Null),
        ("/clean_working_sha256", serde_json::Value::Null),
        ("/store_uuid", serde_json::json!("other")),
    ] {
        let mut trial = wire.clone();
        *trial.pointer_mut(pointer).unwrap() = bad;
        assert!(StatePointer::decode(trial.to_string().as_bytes()).is_err());
    }
    let state_path = fixture.0.join("state.json");
    let original = fs::read(&state_path).unwrap();
    let mut inconsistent = state.clone();
    inconsistent.clean_working = Some(hash(b"another working inventory"));
    let inconsistent = inconsistent.encode().unwrap();
    fs::write(&state_path, &inconsistent).unwrap();
    assert!(matches!(tx.inspect(), Err(TransactionError::StorageFault)));
    assert_eq!(tx.reconcile(), Err(TransactionError::StorageFault));
    assert_eq!(fs::read(&state_path).unwrap(), inconsistent);
    assert_eq!(
        fs::read(fixture.0.join("working/site/metadata.json")).unwrap(),
        bytes
    );
    fs::write(state_path, original).unwrap();
    assert_eq!(tx.inspect().unwrap().status, StartupStatus::Ready);

    fixture.put("working/unrecognized", b"preserve");
    assert_eq!(tx.inspect().unwrap().status, StartupStatus::ExternalEdit);
    fs::remove_file(fixture.0.join("working/unrecognized")).unwrap();
    std::os::unix::fs::symlink(
        fixture.0.join("state.json"),
        fixture.0.join("working/site/radio.json"),
    )
    .unwrap();
    assert_eq!(tx.inspect().unwrap().status, StartupStatus::StorageFault);
    assert_eq!(tx.reconcile(), Err(TransactionError::StorageFault));
}

mod http;
pub(crate) use http::RuntimeFixture;

#[test]
fn durable_zero_port_candidate_shares_prepared_owner_inputs_and_scoped_media() {
    use crate::management::{PreparedConfiguration, ProfileInputs};
    use rpt_advanced_core::config::resources::candidate::ResourceScope;
    use std::sync::Arc;

    let (fixture, store) = Fixture::new();
    let inputs = Arc::new(ProfileInputs {
        messages: rpt_advanced_core::messages::InstalledMessageSources::capture(),
        interfaces: Default::default(),
    });
    let checked = {
        let guard = store.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        first(&tx);
        let selection = tx.inspect().unwrap();
        let candidate = selection.desired.assemble_candidate().unwrap();
        PreparedConfiguration::prepare(&candidate, Some("UTC"), &inputs).unwrap()
    };
    drop(store);
    drop(fixture);
    assert!(Arc::ptr_eq(checked.inputs(), &inputs));
    let runtime = checked.runtime();
    let site = runtime.registry.site_id();
    let scope = ResourceScope::Site(site);
    assert_eq!(runtime.registry.port_keys().count(), 0);
    assert_eq!(runtime.scopes.len(), 1);
    assert_eq!(runtime.scopes[&scope].metadata.name, "first");
    assert_eq!(runtime.scopes[&scope].commands.scope, scope);
    assert_eq!(runtime.scopes[&scope].messages.scope, scope);
    assert!(runtime.scopes[&scope].events.events.is_empty());
    assert!(runtime.acquisition[&scope].sensors.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn management_only_executor_has_no_radio_generation_or_revision_before_adoption() {
    use crate::lifecycle::Engine;
    use rptadv_peer_support::working_files::CaptureError;
    use std::sync::atomic::Ordering;
    let (fixture, provisioning) = Fixture::new();
    let (candidate, inputs) = {
        use crate::management::{PreparedConfiguration, ProfileInputs};
        let guard = provisioning.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        first(&tx);
        let selected = tx.inspect().unwrap();
        let captured = selected.desired.assemble_candidate().unwrap();
        let inputs = std::sync::Arc::new(ProfileInputs {
            messages: rpt_advanced_core::messages::InstalledMessageSources::capture(),
            interfaces: Default::default(),
        });
        let prepared = PreparedConfiguration::prepare(&captured, Some("UTC"), &inputs).unwrap();
        (prepared.runtime().clone(), inputs)
    };
    drop(provisioning);
    let observer = WorkingFiles::open(&fixture.0).unwrap();
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let opened = crate::fixture::RADIO_OPENS.load(Ordering::Acquire);
    let start = || {
        // SAFETY: these fixture descriptors and their provider code outlive the drained executor.
        unsafe {
            Engine::start_management(
                fixture.managed_store()?,
                crate::fixture::host_descriptor(),
                crate::fixture::control_descriptor(),
                rptadv_file_adapter::rptadv_file_adapter_descriptor().cast(),
                rptadv_speech_adapter::rptadv_speech_adapter_descriptor().cast(),
                None,
            )
        }
    };
    let engine = start().unwrap();
    assert!(matches!(
        start(),
        Err(rpt_advanced_core::runtime::RuntimeError::Busy)
    ));
    assert!(
        matches!(observer.try_writer_lease(), Err(CaptureError::Busy)),
        "active control owner must exclude offline maintenance"
    );
    engine
        .run(|host| {
            assert_eq!(host.runtime.revision(), 0);
            assert!(host.runtime.node_names().is_empty());
            assert!(host.runtime.status(0).is_empty());
            assert!(!host.runtime.reload_pending());
            Ok(())
        })
        .unwrap();
    let clock = engine.clock();
    engine
        .run(move |host| {
            use rpt_advanced_core::runtime::RuntimeError;

            let ticket = host.stage_radio_plans(&candidate)?;
            host.prepare_core(&ticket, candidate.clone(), clock)?;
            host.verify_private_basis(&ticket)?;
            let mut stage = || {
                host.runtime.prepare_configuration(
                    candidate.clone(),
                    &host.media,
                    |_, _| panic!("empty registry requested an adapter"),
                    |_, _| panic!("empty registry requested a device"),
                    clock,
                )
            };
            let staged = stage()?;
            let stale = stage()?;
            assert_eq!(host.runtime.revision(), 0);
            assert!(host.runtime.modular_configuration().is_none());
            host.runtime.adopt_configuration(staged, clock)?;
            assert_eq!(host.runtime.revision(), 1);
            assert!(std::sync::Arc::ptr_eq(
                host.runtime.modular_configuration().unwrap(),
                &candidate
            ));
            assert_eq!(
                host.runtime.adopt_configuration(stale, clock),
                Err(RuntimeError::Rejected)
            );
            assert_eq!(
                host.verify_private_basis(&ticket),
                Err(RuntimeError::Rejected)
            );
            assert_eq!(
                host.begin_core_adoption(
                    ticket,
                    "stale".into(),
                    Default::default(),
                    std::sync::Arc::clone(&inputs),
                    clock
                ),
                Err(RuntimeError::Rejected)
            );

            // Even a freshly staged radio ticket waits for the host to observe the Core revision.
            let current = host.stage_radio_plans(&candidate)?;
            assert_eq!(
                host.verify_private_basis(&current),
                Err(RuntimeError::Rejected)
            );
            assert_eq!(host.poll_reload(clock), Ok(true));
            host.verify_private_basis(&current)?;
            assert_eq!(host.runtime.revision(), 1);
            assert!(host.runtime.node_names().is_empty());

            host.prepare_core(&current, candidate, clock)?;
            assert!(host.runtime.stop(clock.now_ms));
            assert_eq!(
                host.begin_core_adoption(
                    current,
                    "after-stop".into(),
                    Default::default(),
                    std::sync::Arc::clone(&inputs),
                    clock
                ),
                Err(RuntimeError::Busy)
            );
            assert!(!host.runtime.reload_rollback_confirmed());
            assert!(!host.modular_rollback_confirmed("after-stop"));
            Ok(())
        })
        .unwrap();
    crate::fixture::CONTROL_SUBMIT_MODE.store(1, Ordering::Release);
    assert!(!engine.stop());
    assert_eq!(observer.try_writer_lease().unwrap_err(), CaptureError::Busy);
    assert!(engine.stop());
    drop(engine);
    drop(observer.try_writer_lease().unwrap());
    assert_eq!(crate::fixture::RADIO_OPENS.load(Ordering::Acquire), opened);
}

#[test]
fn provisioned_store_identity_is_checked_on_independent_reopen() {
    let (fixture, original) = Fixture::new();
    first(&Transaction::new(&original.try_edit().unwrap(), LIMITS));
    drop(original);
    let verified = |identity: ResourceId| {
        let opened = WorkingFiles::open(&fixture.0)
            .unwrap()
            .with_identity(identity.uuid());
        let guard = opened.try_edit().unwrap();
        Transaction::new(&guard, LIMITS)
            .inspect()
            .map(|selected| selected.state.store)
    };
    assert_eq!(
        verified(SITE.parse().unwrap()),
        Err(TransactionError::StorageFault)
    );
    assert_eq!(verified(STORE.parse().unwrap()), Ok(STORE.parse().unwrap()));
}

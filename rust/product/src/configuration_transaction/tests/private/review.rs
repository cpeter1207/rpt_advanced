//! Regression coverage for the encrypted graph adoption review.
use super::*;
use rpt_advanced_core::config::resources::manifest::PrivateReference;
use rptadv_peer_support::{
    sealed_records::{RecordIdentity, RecordScope, SealedLimits, SecretBytes, load_systemd_key},
    working_files::immutable::private_records::PreparedPrivateRecord,
};

fn rejected_public_object(declared_kind: &str, declared_id: &str, config: Value) {
    let supplied =
        json!({"id":declared_id,"kind":declared_kind,"configuration":config}).to_string();
    rejected_public_bytes(&supplied);
}

fn rejected_public_bytes(supplied: &str) {
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let site: ResourceId = SITE.parse().unwrap();
    let (meta, bytes) = prepared("public");
    let id: ResourceId = INSTANCE.parse().unwrap();
    let binding = ResourceBinding {
        id,
        scope: ResourceScope::Site(site),
        kind: ResourceKind::Allstarlink,
    };
    let manifest = PublicManifest::new(
        "public".parse().unwrap(),
        "public".parse().unwrap(),
        site,
        &[],
        [
            (
                meta.registry().by_id(site).unwrap(),
                meta.reference(site).cloned(),
            ),
            (
                binding,
                Some(ObjectReference::new(
                    "public".parse().unwrap(),
                    hash(supplied.as_bytes()),
                )),
            ),
        ],
    )
    .unwrap();
    let result = tx.commit(
        Admission::Provision {
            store: STORE.parse().unwrap(),
        },
        &tx.inventory().unwrap(),
        &manifest,
        &[(site, &bytes), (id, supplied.as_bytes())],
        JOURNAL.parse().unwrap(),
    );
    assert_eq!(result.unwrap_err(), TransactionError::InvalidCandidate);
    assert_eq!(
        fs::read_dir(fixture.0.join("objects")).unwrap().count(),
        0,
        "a rejected batch installed public artifacts"
    );
    assert!(!fixture.0.join("state.json").exists());
}

#[test]
fn review_container_rejected_before_any_public_install() {
    for config in [
        json!({"credentials":"fixture"}),
        json!({"credentials":[{"password":"fixture"}]}),
        json!({"proxy":{"credentials":["fixture"]}}),
    ] {
        rejected_public_object("allstarlink", INSTANCE, config);
    }
}

#[test]
fn review_declared_identity_checked_before_any_public_install() {
    rejected_public_object("phone-patch", INSTANCE, json!({"credentials":"fixture"}));
    rejected_public_object("allstarlink", RECREATED, json!({}));
}

#[test]
fn malformed_registered_objects_never_install_any_part_of_the_batch() {
    let missing = json!({"id":INSTANCE,"kind":"allstarlink"}).to_string();
    let wrong_type = json!({"id":INSTANCE,"kind":"allstarlink","configuration":[]}).to_string();
    for supplied in ["{\"configuration\":", "[]", &missing, &wrong_type] {
        rejected_public_bytes(supplied);
    }
}

/// Raw authoring warnings are value-free. Only the normalized profile enters immutable storage.
pub(super) fn tolerant_authoring(tx: &Transaction<'_, '_>) {
    use rpt_advanced_core::config::resources::{
        ResourceWarning,
        candidate::{CapturedResource, ModularCandidate},
    };
    let selected = tx.inspect().unwrap();
    let manifest = selected.desired.manifest();
    let id: ResourceId = INSTANCE.parse().unwrap();
    let authored=json!({"id":INSTANCE,"kind":"allstarlink","configuration":{"node_number":123,"credentials":[{"password":"fixture"}],"proxy":{"credentials":"fixture"}}}).to_string();
    let captures: Vec<_> = selected
        .desired
        .verified_objects()
        .map(|(key, body)| CapturedResource {
            binding: manifest.registry().by_id(key).unwrap(),
            json: if key == id { authored.as_bytes() } else { body },
        })
        .collect();
    let candidate = ModularCandidate::assemble(manifest.registry(), &captures).unwrap();
    let profiles = candidate.resolve_protocol_profiles().unwrap();
    assert_eq!(
        profiles
            .warnings()
            .iter()
            .filter(|w| w.resource.id == id && w.warning == ResourceWarning::UnknownField)
            .count(),
        2
    );
    let public = Value::Object(profiles.local(id).unwrap().configuration.clone());
    assert_eq!(public, json!({"node_number":123}));
    commit_account_body(tx, "normalized", Some((INSTANCE, public)), &[]).unwrap();
    let accepted = tx.inspect().unwrap();
    assert_eq!(accepted.desired.manifest().private(), manifest.private());
    assert!(
        accepted
            .private
            .credentials()
            .unwrap()
            .get(id, CredentialSlot::AllStarLink)
            .is_some()
    );
    activate(tx);
}

#[test]
fn confirmed_credential_replacement_fences_older_snapshots_and_restore_edits() {
    if maintenance::fix1_keys(
        "configuration_transaction::tests::private::review::confirmed_credential_replacement_fences_older_snapshots_and_restore_edits",
    ) {
        return;
    }
    let (fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let key = KeyId::new("example").unwrap();
    let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
    let id = INSTANCE.parse().unwrap();
    let slot = CredentialSlot::AllStarLink;
    let replace = |revision, value| {
        commit_account(
            &tx,
            revision,
            Some((INSTANCE, 123)),
            &[write(Some(json!(value)), id, slot)],
        )
        .unwrap();
        activate(&tx);
        tx.inspect().unwrap()
    };
    let first = replace("first", "first fixture credential");
    let current = replace("second", "second fixture credential");
    let private = current.desired.manifest().private().unwrap();
    assert_ne!(Some(private), first.desired.manifest().private());
    assert_eq!(
        fs::read(fixture.0.join("manifests/first.json")).unwrap(),
        first.desired.manifest_bytes()
    );

    let relabel = |manifest: &PublicManifest, id: &str, revision: &str| {
        let mut wire: Value = serde_json::from_slice(&manifest.encode()).unwrap();
        wire["id"] = json!(id);
        wire["revision"] = json!(revision);
        PublicManifest::decode(&serde_json::to_vec(&wire).unwrap())
            .unwrap()
            .value
    };
    let working = tx.inventory().unwrap();
    let restore = |selected: &Selected| Admission::Restore {
        state: current.digest,
        working: digest(&working),
        retained: selected.state.desired.clone(),
    };
    let save = || Admission::Save {
        state: current.digest,
    };
    let submit = |admission, manifest: &PublicManifest, edits: &[CredentialEdit]| {
        tx.commit_credentials(
            admission,
            &working,
            manifest,
            &[],
            JOURNAL.parse().unwrap(),
            edits,
        )
    };
    let previous = relabel(first.desired.manifest(), "renewed", "renewed");
    let fresh = relabel(current.desired.manifest(), "renewed", "renewed");
    assert_eq!(
        submit(save(), &previous, &[]).unwrap_err(),
        TransactionError::InvalidCandidate
    );
    assert_eq!(
        submit(restore(&first), &previous, &[]).unwrap_err(),
        TransactionError::InvalidCandidate
    );
    assert_eq!(
        submit(restore(&current), &fresh, &[write(None, id, slot)]).unwrap_err(),
        TransactionError::InvalidCandidate
    );
    for (id, revision) in [("renewed", "second"), ("second", "renewed")] {
        let reused = relabel(current.desired.manifest(), id, revision);
        assert_eq!(
            submit(restore(&current), &reused, &[]).unwrap_err(),
            TransactionError::Conflict
        );
    }
    assert_eq!(tx.inspect().unwrap().digest, current.digest);
    assert!(!fixture.0.join(format!("journals/{JOURNAL}.json")).exists());

    submit(save(), &fresh, &[]).unwrap();
    activate(&tx);
    let selected = tx.inspect().unwrap();
    assert_eq!(selected.desired.manifest().private(), Some(private));
    assert!(
        selected
            .private
            .credentials()
            .unwrap()
            .get(id, slot)
            .is_some_and(|value| value.expose_bytes() == b"second fixture credential")
    );
}

#[test]
fn first_account_save_counts_the_public_graph_and_both_encrypted_records() {
    if maintenance::fix1_keys(
        "configuration_transaction::tests::private::review::first_account_save_counts_the_public_graph_and_both_encrypted_records",
    ) {
        return;
    }
    let (fixture, store) = Fixture::new();
    let key = KeyId::new("example").unwrap();
    let slot = CredentialSlot::AllStarLink;
    let id = INSTANCE.parse().unwrap();
    let limits = |max_paths, max_file_bytes| CaptureLimits {
        max_paths,
        max_file_bytes,
        ..LIMITS
    };
    {
        let guard = store.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
        first(&tx);
        let original = tx.inspect().unwrap();
        let working = digest(&tx.inventory().unwrap());
        let save = |tx: &Transaction<'_, '_>, password: &str| {
            commit_account(
                tx,
                "account",
                Some((INSTANCE, 123)),
                &[write(Some(json!(password)), id, slot)],
            )
        };
        let overlong = "x".repeat(1500);
        // A 1,402-byte JSON string grows past the cap when sealed.
        let exceeds_envelope_limit = "x".repeat(1400);
        for (paths, bytes, password) in [
            (2, LIMITS.max_file_bytes, "fixture"),
            (3, LIMITS.max_file_bytes, "fixture"),
            (4, LIMITS.max_file_bytes, "fixture"),
            (5, 1500, overlong.as_str()),
            (5, 1500, exceeds_envelope_limit.as_str()),
        ] {
            let bounded = Transaction::new(&guard, limits(paths, bytes)).with_write_key(&key);
            assert_eq!(
                save(&bounded, password).unwrap_err(),
                TransactionError::InvalidCandidate
            );
            assert_eq!(tx.inspect().unwrap().digest, original.digest);
            assert_eq!(digest(&tx.inventory().unwrap()), working);
            assert_eq!(fs::read_dir(fixture.0.join("private")).unwrap().count(), 0);
        }
        let fits = Transaction::new(&guard, limits(5, LIMITS.max_file_bytes)).with_write_key(&key);
        save(&fits, "fixture").unwrap();
        activate(&fits);
    }
    drop(store);

    let reopened = WorkingFiles::open(&fixture.0).unwrap();
    let guard = reopened.try_edit().unwrap();
    for paths in [4, 5] {
        let selected = Transaction::new(&guard, limits(paths, LIMITS.max_file_bytes))
            .inspect()
            .unwrap();
        assert_eq!(selected.state.desired.revision.as_str(), "account");
        assert!(selected.desired.assemble_candidate().is_ok());
        if paths == 4 {
            assert_eq!(selected.status, StartupStatus::SecretsUnavailable);
            assert_eq!(selected.private.configured(id, slot), None);
        } else {
            assert_eq!(selected.status, StartupStatus::Ready);
            assert_eq!(selected.private.configured(id, slot), Some(true));
        }
    }
}

/// Materialize a retained fixture whose authenticated leaf used a different delivered key.
pub(super) fn mixed_key_selection(
    tx: &Transaction<'_, '_>,
    fixture: &Fixture,
    selected_key: &KeyId,
    other_key: &KeyId,
) {
    let selected = tx.inspect().unwrap();
    let store = selected.state.store;
    let root = selected.desired.manifest().private().unwrap();
    let limits = SealedLimits {
        max_plaintext_bytes: 10000,
        max_document_bytes: 10000,
    };
    let scope =
        |r: PrivateReference| RecordScope::new(&store.to_string(), &r.record.to_string()).unwrap();
    let open = |r: PrivateReference| {
        tx.guard
            .open_private_record(
                RecordIdentity::new(scope(r), &r.version.to_string()).unwrap(),
                r.sha256.as_bytes(),
                tx.artifact_limits(),
                limits,
            )
            .unwrap()
    };
    let reseal = |r: PrivateReference, bytes: &SecretBytes, key: &KeyId| {
        let record =
            PreparedPrivateRecord::seal(&load_systemd_key(key).unwrap(), &scope(r), bytes, limits)
                .unwrap();
        let stored = tx
            .guard
            .install_private_record(&record, tx.artifact_limits())
            .unwrap();
        PrivateReference {
            record: r.record,
            version: stored
                .identity()
                .object_version()
                .to_string()
                .parse()
                .unwrap(),
            sha256: ContentHash::from_bytes(*stored.sha256()),
        }
    };
    let mut duplicate_index: Value =
        serde_json::from_slice(open(root).plaintext().expose_bytes()).unwrap();
    let rows = duplicate_index["records"].as_array_mut().unwrap();
    let first_leaf = PrivateReference::decode(&rows[0][1]).unwrap();
    rows.push(rows[0].clone());
    let duplicate_root = reseal(
        root,
        &SecretBytes::new(serde_json::to_vec(&duplicate_index).unwrap()),
        selected_key,
    );
    let (private, owners) = tx.private_graph_owner(store, &selected.desired);
    let mut opened = Vec::new();
    let rejected = private.select_with(Some(duplicate_root), owners, |reference, remaining| {
        let record = private.open(reference, remaining)?;
        opened.push(reference);
        Ok(record)
    });
    assert_eq!(opened, [duplicate_root, first_leaf]);
    assert_eq!(rejected.state(), SecretsState::Error);

    let mut index: Value = serde_json::from_slice(open(root).plaintext().expose_bytes()).unwrap();
    let reference = &mut index["records"][0][1];
    let leaf = PrivateReference::decode(reference).unwrap();
    *reference = reseal(leaf, open(leaf).plaintext(), other_key).encode();
    let changed = reseal(
        root,
        &SecretBytes::new(serde_json::to_vec(&index).unwrap()),
        selected_key,
    );
    let manifest_path = fixture.0.join("manifests/first.json");
    let state_path = fixture.0.join("state.json");
    let original_manifest = fs::read(&manifest_path).unwrap();
    let original_state = fs::read(&state_path).unwrap();
    let manifest = selected
        .desired
        .manifest()
        .encode_with_private(Some(changed));
    let mut state = selected.state;
    state.desired.sha256 = hash(&manifest);
    state.last_known_good = Some(state.desired.clone());
    fs::write(&manifest_path, manifest).unwrap();
    fs::write(&state_path, state.encode().unwrap()).unwrap();
    let mixed = tx.inspect().unwrap();
    assert_eq!(mixed.status, StartupStatus::SecretsUnavailable);
    assert!(mixed.desired.assemble_candidate().is_ok());
    assert!(
        mixed
            .private
            .configured(INSTANCE.parse().unwrap(), CredentialSlot::AllStarLink)
            .is_none()
    );
    assert_eq!(tx.reconcile(), Err(TransactionError::SecretsUnavailable));
    assert_eq!(
        tx.record_activation(&mixed, Activation::Confirmed)
            .unwrap_err()
            .error,
        TransactionError::SecretsUnavailable
    );
    assert_eq!(
        commit_account(tx, "mixed", Some((INSTANCE, 123)), &[]).unwrap_err(),
        TransactionError::SecretsUnavailable
    );
    fs::write(manifest_path, original_manifest).unwrap();
    fs::write(state_path, original_state).unwrap();
}
